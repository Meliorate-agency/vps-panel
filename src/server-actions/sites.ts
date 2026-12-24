"use server";

import { revalidatePath } from "next/cache";
import { redirect } from "next/navigation";
import { agent, AgentError, type SiteMode, type SiteStatus } from "@/lib/agent";
import { isSubdomainName } from "@/lib/domainName";
import { changeAppPort, PortChangeError, type PortChange } from "@/lib/appPort";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { config } from "@/lib/config";
import { db } from "@/lib/db";
import { agentErrorMessage } from "@/lib/redirects";
import { pollSslTaskAndReconcile } from "@/lib/sslReconciler";
import type { SslTaskResult } from "@/lib/sslTaskResult";
import { ensureDnsZone } from "./_dns_ensure";

export type ActionResult<T = undefined> =
  | { ok: true; data?: T; taskId?: string; warnings?: string[] }
  | { ok: false; error: string }
  | { ok: false; error: string; conflict: "agent_only"; domain: string };

const FQDN_RE = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$/;
const FOLDER_RE = /^\/[A-Za-z0-9._/-]+$/;

type ResolvedRoute =
  | {
      mode: SiteMode;
      upstreamPort: number | null;
      folderPath: string | null;
    }
  | { mode: "dns_only"; upstreamPort: null; folderPath: null };

function resolveRoute(
  domain: string,
  mode: string,
  rawPort: FormDataEntryValue | null,
  rawFolder: FormDataEntryValue | null,
): ResolvedRoute | { error: string } {
  if (mode === "port") {
    const port = Number(rawPort ?? 0);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      return { error: "upstream_port must be 1..65535" };
    }
    if (port === 80 || port === 443) {
      return {
        error: `upstream_port ${port} is nginx itself, so the site would proxy to itself; use the port the app listens on`,
      };
    }
    if (port === 10000) {
      return {
        error: "port 10000 is this panel itself; use the port the app listens on",
      };
    }
    return { mode: "port", upstreamPort: port, folderPath: null };
  }
  if (mode === "folder") {
    const folder = String(rawFolder ?? "").trim() || `/var/www/${domain}`;
    if (!FOLDER_RE.test(folder) || folder.split("/").includes("..") || folder.length > 256) {
      return { error: "invalid folder_path" };
    }
    if (!/^\/(var\/www|srv\/drive)\/[^/]/.test(folder) || folder.startsWith("/var/www/vps-panel-acme")) {
      return { error: "a site folder must be inside /var/www/ or /srv/drive/" };
    }
    if (/^\/srv\/drive\/+restores(\/|$)/.test(folder)) {
      return {
        error: "/srv/drive/restores holds restored backups; copy the website into a folder of its own first",
      };
    }
    return { mode: "folder", upstreamPort: null, folderPath: folder };
  }
  if (mode === "dns_only") {
    return { mode: "dns_only", upstreamPort: null, folderPath: null };
  }
  return { error: "mode must be 'port', 'folder', or 'dns_only'" };
}

type ParsedForm =
  | {
      ok: true;
      domain: string;
      route: ResolvedRoute;
      forceWwwRedirect: boolean;
      issueSsl: boolean;
      createDnsZone: boolean;
      configureMail: boolean;
      ipv6: boolean | undefined;
    }
  | { ok: false; result: ActionResult };

function parseAndValidate(fd: FormData): ParsedForm {
  const domain = String(fd.get("domain") ?? "").trim().toLowerCase();
  const mode = String(fd.get("mode") ?? "port");
  const issueSsl = fd.get("issue_ssl") === "on";
  let forceWwwRedirect = fd.get("force_www_redirect") === "on";
  const createDnsZone = fd.get("create_dns_zone") === "on";
  let configureMail = fd.get("configure_mail") === "on";
  const rawIpv6 = fd.get("ipv6");
  const ipv6 = rawIpv6 === "on" ? true : rawIpv6 === "off" ? false : undefined;

  if (!FQDN_RE.test(domain)) {
    return { ok: false, result: { ok: false, error: "invalid domain" } };
  }
  if (forceWwwRedirect && domain.startsWith("www.")) {
    return {
      ok: false,
      result: { ok: false, error: "cannot force www redirect on a www subdomain" },
    };
  }
  if (isSubdomainName(domain)) {
    forceWwwRedirect = false;
    configureMail = false;
  }
  const route = resolveRoute(domain, mode, fd.get("upstream_port"), fd.get("folder_path"));
  if ("error" in route) {
    return { ok: false, result: { ok: false, error: route.error } };
  }
  return {
    ok: true,
    domain,
    route,
    forceWwwRedirect,
    issueSsl,
    createDnsZone,
    configureMail,
    ipv6,
  };
}

function boundAppFor(domain: string): string | null {
  const row = db()
    .prepare(`SELECT name FROM apps WHERE subdomain = ?`)
    .get(domain) as { name: string } | undefined;
  return row?.name ?? null;
}

function checkAppSubdomainCollision(domain: string): ActionResult | null {
  const conflictApp = db()
    .prepare(`SELECT name FROM apps WHERE subdomain = ?`)
    .get(domain) as { name: string } | undefined;
  if (conflictApp) {
    return { ok: false, error: `domain is in use by app "${conflictApp.name}"` };
  }
  return null;
}

type SiteRoute = {
  mode: SiteMode;
  upstreamPort: number | null;
  folderPath: string | null;
};

async function doCreate(
  actorId: number,
  domain: string,
  route: SiteRoute,
  forceWwwRedirect: boolean,
  issueSsl: boolean,
  auditAction: "sites.create" | "sites.replace",
): Promise<ActionResult> {
  try {
    const replace = auditAction === "sites.replace";
    const body = {
      domain,
      mode: route.mode,
      upstream_port: route.upstreamPort,
      folder_path: route.folderPath,
      force_www_redirect: forceWwwRedirect,
      issue_ssl: issueSsl,
      replace,
    };
    const resp = await agent.sites.create(body);
    const conn = db();
    conn.transaction(() => {
      if (replace) conn.prepare(`DELETE FROM sites WHERE domain = ?`).run(domain);
      conn
        .prepare(
          `INSERT INTO sites (domain, mode, upstream_port, folder_path, force_www_redirect, ssl_requested, ssl_issued_at, last_ssl_error)
           VALUES (?, ?, ?, ?, ?, ?, NULL, NULL)`,
        )
        .run(
          domain,
          route.mode,
          route.upstreamPort,
          route.folderPath,
          forceWwwRedirect ? 1 : 0,
          issueSsl ? 1 : 0,
        );
    })();

    if (issueSsl && resp.task_id) {
      pollSslTaskAndReconcile(domain, resp.task_id, actorId);
    }

    writeAudit({
      actorId,
      action: auditAction,
      target: domain,
      request: {
        mode: route.mode,
        upstream_port: route.upstreamPort,
        folder_path: route.folderPath,
        force_www_redirect: forceWwwRedirect,
        issue_ssl: issueSsl,
      },
      result: "ok",
      message: resp.task_id ? `ssl task ${resp.task_id}` : undefined,
    });
    revalidatePath("/domains");
    revalidatePath("/firewall");
    return { ok: true, taskId: resp.task_id ?? undefined };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId,
      action: auditAction,
      target: domain,
      result: "error",
      message: msg,
    });
    if (
      e instanceof AgentError &&
      e.status === 409 &&
      e.body.includes(`site for ${domain} already exists`)
    ) {
      return { ok: false, error: msg, conflict: "agent_only", domain };
    }
    return { ok: false, error: msg };
  }
}

async function ensureMailDomain(
  actorId: number,
  domain: string,
  opts: { issueSsl: boolean },
): Promise<string | null> {
  try {
    const resp = await agent.mail.createDomain(domain, { issueSsl: opts.issueSsl });
    writeAudit({
      actorId,
      action: "mail.domains.create",
      target: domain,
      result: "ok",
      message:
        [resp.note, resp.ssl_task_id ? `mail ssl task ${resp.ssl_task_id}` : ""]
          .filter(Boolean)
          .join(" ") || undefined,
    });
    return resp.note ? `Mail for ${domain}: ${resp.note}` : null;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId,
      action: "mail.domains.create",
      target: domain,
      result: "error",
      message: msg,
    });
    return `Mail for ${domain} was not set up: ${msg}`;
  }
}

export async function createSiteAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const parsed = parseAndValidate(fd);
  if (!parsed.ok) return parsed.result;
  const { domain, route, forceWwwRedirect, issueSsl, createDnsZone, configureMail, ipv6 } = parsed;

  if (domain === config.panelHost.toLowerCase()) {
    return {
      ok: false,
      error: `${domain} is the panel's own hostname and is already served by the panel.`,
    };
  }

  const collision = checkAppSubdomainCollision(domain);
  if (collision) return collision;

  if (
    route.mode !== "dns_only" &&
    db().prepare(`SELECT 1 FROM sites WHERE domain = ?`).get(domain)
  ) {
    return { ok: false, error: "site already exists" };
  }

  const warnings: string[] = [];
  if (createDnsZone) {
    const w = await ensureDnsZone(s.userId, domain, { ipv6 });
    if (w) warnings.push(w);
  }

  if (configureMail) {
    const siteWillIssueSsl = route.mode !== "dns_only" && issueSsl;
    const w = await ensureMailDomain(s.userId, domain, { issueSsl: !siteWillIssueSsl });
    if (w) warnings.push(w);
  }

  let siteResult: ActionResult = { ok: true };
  if (route.mode !== "dns_only") {
    siteResult = await doCreate(
      s.userId,
      domain,
      { mode: route.mode, upstreamPort: route.upstreamPort, folderPath: route.folderPath },
      forceWwwRedirect,
      issueSsl,
      "sites.create",
    );
  }

  revalidatePath("/domains");
  if (siteResult.ok && warnings.length > 0) {
    return { ...siteResult, warnings };
  }
  return siteResult;
}

type SiteWwwFacts = {
  www_served_by?: string | null;
  force_www_parent?: string | null;
};

async function wwwClashBeforeReplace(domain: string, forceWww: boolean): Promise<string | null> {
  let facts: SiteStatus & SiteWwwFacts;
  try {
    facts = (await agent.sites.status(domain)) as SiteStatus & SiteWwwFacts;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    return `could not check ${domain} on the server before replacing it, so nothing was changed: ${msg}`;
  }
  if (forceWww && facts.www_served_by) {
    return (
      `www.${domain} is served by a vhost of its own (${facts.www_served_by}), so nginx would ` +
      `ignore Force www on ${domain}. Nothing was replaced: remove the www.${domain} site ` +
      `first, or replace with Force www off.`
    );
  }
  if (facts.force_www_parent) {
    const parent = facts.force_www_parent;
    return (
      `${parent} already serves ${domain} through Force www. Nothing was replaced: turn ` +
      `Force www off on ${parent} first, then replace ${domain}.`
    );
  }
  return null;
}

export async function replaceSiteAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const parsed = parseAndValidate(fd);
  if (!parsed.ok) return parsed.result;
  const { domain, route, forceWwwRedirect, issueSsl } = parsed;
  if (route.mode === "dns_only") {
    return { ok: false, error: "cannot replace a site with a DNS-only entry" };
  }

  const collision = checkAppSubdomainCollision(domain);
  if (collision) return collision;

  const clash = await wwwClashBeforeReplace(domain, forceWwwRedirect);
  if (clash) {
    writeAudit({
      actorId: s.userId,
      action: "sites.replace",
      target: domain,
      result: "error",
      message: clash,
    });
    return { ok: false, error: clash };
  }

  return doCreate(
    s.userId,
    domain,
    { mode: route.mode, upstreamPort: route.upstreamPort, folderPath: route.folderPath },
    forceWwwRedirect,
    issueSsl,
    "sites.replace",
  );
}

export async function adoptSiteAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const parsed = parseAndValidate(fd);
  if (!parsed.ok) return parsed.result;
  const { domain, route, forceWwwRedirect, issueSsl } = parsed;
  if (route.mode === "dns_only") {
    return { ok: false, error: "cannot adopt a DNS-only entry" };
  }

  const existingSite = db()
    .prepare(`SELECT 1 FROM sites WHERE domain = ?`)
    .get(domain);
  if (existingSite) return { ok: false, error: "site already exists" };

  const collision = checkAppSubdomainCollision(domain);
  if (collision) return collision;

  const certNow = await agent.sites.status(domain).catch(() => null);
  const hasCert = !!certNow?.cert_exists && (certNow.days_remaining ?? -1) >= 0;
  const sslRequested = issueSsl && hasCert;

  try {
    db()
      .prepare(
        `INSERT INTO sites (domain, mode, upstream_port, folder_path, force_www_redirect, ssl_requested, ssl_issued_at, last_ssl_error)
         VALUES (?, ?, ?, ?, ?, ?, ${sslRequested ? "datetime('now')" : "NULL"}, NULL)`,
      )
      .run(
        domain,
        route.mode,
        route.upstreamPort,
        route.folderPath,
        forceWwwRedirect ? 1 : 0,
        sslRequested ? 1 : 0,
      );
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "sites.adopt",
      target: domain,
      result: "error",
      message: msg,
    });
    if (msg.includes("UNIQUE") || msg.includes("constraint")) {
      return { ok: false, error: "site already exists" };
    }
    return { ok: false, error: msg };
  }

  writeAudit({
    actorId: s.userId,
    action: "sites.adopt",
    target: domain,
    request: {
      mode: route.mode,
      upstream_port: route.upstreamPort,
      folder_path: route.folderPath,
      force_www_redirect: forceWwwRedirect,
      issue_ssl: issueSsl,
    },
    result: "ok",
  });
  revalidatePath("/domains");
  revalidatePath("/firewall");
  return { ok: true };
}

export async function siteFormDispatchAction(
  prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const intent = String(fd.get("intent") ?? "create");
  if (intent === "replace") return replaceSiteAction(prev, fd);
  if (intent === "adopt") return adoptSiteAction(prev, fd);
  return createSiteAction(prev, fd);
}

function showWarningOnDomains(warning: string): never {
  redirect(`/domains?warning=${encodeURIComponent(warning)}`);
}

export async function removeAgentOnlySiteAction(domain: string): Promise<ActionResult> {
  const s = await requireAdmin();
  let warning: string | undefined;
  try {
    const deleted = await agent.sites.delete(domain);
    warning = deleted.warning;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "sites.remove_agent_only",
      target: domain,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
  writeAudit({
    actorId: s.userId,
    action: "sites.remove_agent_only",
    target: domain,
    result: "ok",
    message: warning,
  });
  revalidatePath("/domains");
  if (warning) showWarningOnDomains(warning);
  return { ok: true };
}

export async function deleteSiteAction(domain: string): Promise<ActionResult> {
  const s = await requireAdmin();
  const boundApp = boundAppFor(domain);
  if (boundApp) {
    redirect(
      `/domains?error=${encodeURIComponent(
        `${domain} is bound to app "${boundApp}" - remove the domain on /apps/${boundApp} first.`,
      )}`,
    );
  }
  let warning: string | undefined;
  try {
    const deleted = await agent.sites.delete(domain);
    warning = deleted.warning;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "sites.delete",
      target: domain,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
  db().prepare(`DELETE FROM sites WHERE domain = ?`).run(domain);
  db().prepare(`DELETE FROM redirects WHERE domain = ?`).run(domain);
  writeAudit({
    actorId: s.userId,
    action: "sites.delete",
    target: domain,
    result: "ok",
    message: warning,
  });
  revalidatePath("/domains");
  revalidatePath(`/domains/${encodeURIComponent(domain)}`);
  if (warning) showWarningOnDomains(warning);
  return { ok: true };
}

export type RouteUpdateResult =
  | ({ ok: true } & Partial<PortChange>)
  | { ok: false; error: string; log?: string[] };

export async function updateSiteRouteAction(
  domain: string,
  _prev: RouteUpdateResult | null,
  fd: FormData,
): Promise<RouteUpdateResult> {
  const s = await requireAdmin();
  const mode = String(fd.get("mode") ?? "port");
  const issueSsl = fd.get("issue_ssl") === "on";
  const forceWwwRedirect = fd.get("force_www_redirect") === "on";
  if (forceWwwRedirect && domain.startsWith("www.")) {
    return { ok: false, error: "cannot force www redirect on a www subdomain" };
  }
  const route = resolveRoute(domain, mode, fd.get("upstream_port"), fd.get("folder_path"));
  if ("error" in route) return { ok: false, error: route.error };
  if (route.mode === "dns_only") {
    return { ok: false, error: "cannot update an existing site to dns_only" };
  }

  const conn = db();
  if (!conn.prepare(`SELECT 1 FROM sites WHERE domain = ?`).get(domain)) {
    return { ok: false, error: "site not found" };
  }

  const boundApp = boundAppFor(domain);
  if (boundApp && route.mode !== "port") {
    return {
      ok: false,
      error: `${domain} is the domain of app "${boundApp}", so it cannot show a folder - remove the domain on /apps/${boundApp} first.`,
    };
  }

  let moved: PortChange | null = null;
  if (boundApp && route.upstreamPort !== null) {
    try {
      moved = await changeAppPort(s.userId, domain, route.upstreamPort);
    } catch (e: unknown) {
      return {
        ok: false,
        error: e instanceof Error ? e.message : String(e),
        log: e instanceof PortChangeError && e.log.length > 0 ? e.log : undefined,
      };
    } finally {
      revalidatePath("/apps");
      revalidatePath(`/apps/${encodeURIComponent(boundApp)}`);
      revalidatePath("/domains");
      revalidatePath(`/domains/${encodeURIComponent(domain)}`);
    }
  }

  let sslTaskId: string | null = null;
  try {
    const resp = await agent.sites.update(domain, {
      mode: route.mode,
      upstream_port: route.upstreamPort,
      folder_path: route.folderPath,
      force_www_redirect: forceWwwRedirect,
      issue_ssl: issueSsl,
    });
    sslTaskId = resp.task_id ?? null;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "sites.update_route",
      target: domain,
      result: "error",
      message: msg,
    });
    return {
      ok: false,
      error: moved ? `${moved.message} The other settings were not saved: ${msg}` : msg,
      log: moved?.log,
    };
  }
  conn
    .prepare(
      `UPDATE sites
          SET mode = ?, upstream_port = ?, folder_path = ?,
              force_www_redirect = ?, ssl_requested = ?
        WHERE domain = ?`,
    )
    .run(
      route.mode,
      route.upstreamPort,
      route.folderPath,
      forceWwwRedirect ? 1 : 0,
      issueSsl ? 1 : 0,
      domain,
    );
  if (sslTaskId) {
    conn.prepare(`UPDATE sites SET last_ssl_error = NULL WHERE domain = ?`).run(domain);
    pollSslTaskAndReconcile(domain, sslTaskId, s.userId);
  }
  writeAudit({
    actorId: s.userId,
    action: "sites.update_route",
    target: domain,
    request: {
      mode: route.mode,
      upstream_port: route.upstreamPort,
      folder_path: route.folderPath,
      force_www_redirect: forceWwwRedirect,
      issue_ssl: issueSsl,
    },
    result: "ok",
  });
  revalidatePath("/domains");
  revalidatePath(`/domains/${encodeURIComponent(domain)}`);
  return { ok: true, ...moved };
}

export async function renewSslAction(domain: string): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await agent.ssl.renew(domain);
    db()
      .prepare(`UPDATE sites SET last_ssl_error = NULL WHERE domain = ?`)
      .run(domain);
    writeAudit({
      actorId: s.userId,
      action: "sites.ssl_renew",
      target: domain,
      result: "ok",
    });
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "sites.ssl_renew",
      target: domain,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
  revalidatePath("/domains");
  revalidatePath(`/domains/${encodeURIComponent(domain)}`);
  return { ok: true };
}

export async function renewSslTaskAction(domain: string): Promise<SslTaskResult> {
  const s = await requireAdmin();
  try {
    const resp = await agent.ssl.renew(domain);
    db()
      .prepare(`UPDATE sites SET last_ssl_error = NULL WHERE domain = ?`)
      .run(domain);
    writeAudit({
      actorId: s.userId,
      action: "sites.ssl_renew",
      target: domain,
      result: "ok",
      message: `task ${resp.task_id}`,
    });
    return { ok: true, taskId: resp.task_id };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "sites.ssl_renew",
      target: domain,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export async function retrySslAction(domain: string): Promise<ActionResult> {
  const s = await requireAdmin();
  const conn = db();
  const row = conn
    .prepare(
      `SELECT mode, upstream_port, folder_path, force_www_redirect
         FROM sites WHERE domain = ?`,
    )
    .get(domain) as
    | {
        mode: string;
        upstream_port: number | null;
        folder_path: string | null;
        force_www_redirect: number;
      }
    | undefined;
  if (!row) return { ok: false, error: "site not found" };

  try {
    const resp = await agent.sites.update(domain, {
      mode: row.mode as SiteMode,
      upstream_port: row.upstream_port,
      folder_path: row.folder_path,
      force_www_redirect: row.force_www_redirect === 1,
      issue_ssl: true,
    });
    conn
      .prepare(
        `UPDATE sites SET ssl_requested = 1, last_ssl_error = NULL WHERE domain = ?`,
      )
      .run(domain);
    if (resp.task_id) {
      pollSslTaskAndReconcile(domain, resp.task_id, s.userId);
    }
    writeAudit({
      actorId: s.userId,
      action: "sites.ssl_retry",
      target: domain,
      result: "ok",
      message: resp.task_id ? `ssl task ${resp.task_id}` : undefined,
    });
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    conn
      .prepare(`UPDATE sites SET last_ssl_error = ? WHERE domain = ?`)
      .run(msg, domain);
    writeAudit({
      actorId: s.userId,
      action: "sites.ssl_retry",
      target: domain,
      result: "error",
      message: msg,
    });
  }
  revalidatePath("/domains");
  revalidatePath(`/domains/${encodeURIComponent(domain)}`);
  return { ok: true };
}

export async function installSslAction(domain: string): Promise<ActionResult> {
  const s = await requireAdmin();
  if (!FQDN_RE.test(domain)) return { ok: false, error: "invalid domain" };

  const collision = checkAppSubdomainCollision(domain);
  if (collision) return collision;

  const existing = db()
    .prepare(`SELECT 1 FROM sites WHERE domain = ?`)
    .get(domain);
  if (existing) return { ok: false, error: "site already exists" };

  await ensureDnsZone(s.userId, domain);

  const result = await doCreate(
    s.userId,
    domain,
    { mode: "folder", upstreamPort: null, folderPath: `/var/www/${domain}` },
    false,
    true,
    "sites.create",
  );
  if (result.ok === false) {
    if ("conflict" in result && result.conflict === "agent_only") {
      return {
        ok: false,
        error:
          "Domain already has an nginx vhost on the agent; use the Add domain form to Adopt or Replace.",
      };
    }
    return { ok: false, error: result.error };
  }
  revalidatePath("/domains");
  return { ok: true };
}

export async function saveNginxCustomAction(
  domain: string,
  _prev: ActionResult<{ directives: string }> | null,
  fd: FormData,
): Promise<ActionResult<{ directives: string }>> {
  const s = await requireAdmin();
  const directives = String(fd.get("directives") ?? "");
  if (directives.length > 32 * 1024) {
    return { ok: false, error: "custom directives are limited to 32 KB" };
  }
  try {
    const saved = await agent.nginxCustom.put(domain, directives);
    writeAudit({
      actorId: s.userId,
      action: "sites.set_nginx_custom",
      target: domain,
      request: { directives },
      result: "ok",
    });
    revalidatePath(`/domains/${domain}`);
    revalidatePath("/apps/[name]", "page");
    return { ok: true, data: { directives: saved.directives } };
  } catch (e: unknown) {
    const msg = agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
    writeAudit({
      actorId: s.userId,
      action: "sites.set_nginx_custom",
      target: domain,
      request: { directives },
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}
