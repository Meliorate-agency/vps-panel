import "server-only";
import { agent, AgentError, type AppRoutingResp, type CreateSite } from "./agent";
import { serviceOnPort } from "./appSlots";
import { writeAudit } from "./audit";
import { db } from "./db";

export type PortChange = { message: string; warning?: string; log?: string[] };

export class PortChangeError extends Error {
  constructor(message: string, public log: string[] = []) {
    super(message);
  }
}

type SiteRow = {
  mode: CreateSite["mode"];
  upstream_port: number | null;
  folder_path: string | null;
  force_www_redirect: number;
};

export function boundAppOf(domain: string): { name: string; port: number } | null {
  const row = db().prepare(`SELECT name, port FROM apps WHERE subdomain = ?`).get(domain) as
    | { name: string; port: number }
    | undefined;
  return row ?? null;
}

function portProblem(app: string, port: number): string | null {
  if (port < 1024) return `an app's port must be between 1024 and 65535`;
  const service = serviceOnPort(port);
  if (service) return `port ${port} belongs to the service ${service}; choose another one`;
  const other = db().prepare(`SELECT name FROM apps WHERE port = ? AND name != ?`).get(port, app) as
    | { name: string }
    | undefined;
  return other ? `port ${port} is already used by app ${other.name}; choose another one` : null;
}

function reasonOf(e: unknown): string {
  let text = e instanceof Error ? e.message : String(e);
  if (e instanceof AgentError) {
    try {
      text = String((JSON.parse(e.body) as { error?: unknown }).error ?? e.body);
    } catch {
      text = e.body;
    }
  }
  return text.replace(/^(invalid input|conflict): /, "");
}

export async function changeAppPort(
  actorId: number | null,
  domain: string,
  port: number,
): Promise<PortChange | null> {
  const app = boundAppOf(domain);
  const site = db()
    .prepare(`SELECT mode, upstream_port, folder_path, force_www_redirect FROM sites WHERE domain = ?`)
    .get(domain) as SiteRow | undefined;
  if (!app || !site || app.port === port) return null;

  const problem = portProblem(app.name, port);
  if (problem) throw new PortChangeError(problem);

  const audit = (result: "ok" | "error", message?: string) =>
    writeAudit({
      actorId,
      action: "apps.port.set",
      target: app.name,
      request: { domain, from: app.port, to: port },
      result,
      message,
    });
  const route = (mode: SiteRow["mode"], upstream: number | null, folder: string | null) =>
    agent.sites.update(domain, {
      mode,
      upstream_port: upstream,
      folder_path: folder,
      force_www_redirect: site.force_www_redirect === 1,
      issue_ssl: false,
    });
  const routeBack = () =>
    route(site.mode, site.upstream_port, site.folder_path).then(
      () => "",
      (e: unknown) => ` ${domain} could not be pointed back and still goes to port ${port}: ${reasonOf(e)}`,
    );

  let resp: AppRoutingResp;
  try {
    await route("port", port, null);
  } catch (e: unknown) {
    audit("error", reasonOf(e));
    throw new PortChangeError(reasonOf(e));
  }
  try {
    resp = await agent.apps.setRouting(app.name, { subdomain: domain, port, port_change: true });
  } catch (e: unknown) {
    const reason = reasonOf(e) + (await routeBack());
    audit("error", reason);
    throw new PortChangeError(reason);
  }

  const [why, ...journal] = resp.log;
  if (resp.state === "kept") {
    const left = await routeBack();
    const back = resp.bound
      ? `It runs on port ${app.port} again.`
      : `Its settings are back on port ${app.port}, but it did not come up there either.`;
    const reason = `${app.name} did not come up on port ${port} (${why}). ${back}${left}`;
    audit("error", reason);
    throw new PortChangeError(reason, journal);
  }

  const conn = db();
  conn.transaction(() => {
    conn.prepare(`UPDATE apps SET port = ? WHERE name = ?`).run(port, app.name);
    conn
      .prepare(`UPDATE sites SET mode = 'port', upstream_port = ?, folder_path = NULL WHERE domain = ?`)
      .run(port, domain);
  })();

  const others = (
    conn
      .prepare(`SELECT domain FROM sites WHERE mode = 'port' AND upstream_port = ? AND domain != ? ORDER BY domain`)
      .all(app.port, domain) as { domain: string }[]
  ).map((r) => r.domain);
  const warnings: string[] = [];
  if (others.length > 0) {
    warnings.push(
      `${others.join(", ")} still ${others.length > 1 ? "point" : "points"} to the old port ${app.port}. Change the port there too if it should show ${app.name}.`,
    );
  }
  let message = `${app.name} was restarted on port ${port} and ${domain} points to it.`;
  if (resp.state === "stopped") {
    message = `${domain} and ${app.name} now use port ${port}. ${app.name} was not running, so it was not started; press Start on its page when you want it up.`;
  } else if (!resp.bound) {
    message = `${domain} and ${app.name} now use port ${port}.`;
    warnings.unshift(
      `${app.name} did not come up on it (${why}) and was stopped. It was not answering on port ${app.port} before either.`,
    );
  }
  audit("ok", [message, ...warnings].join(" "));
  return {
    message,
    warning: warnings.length > 0 ? warnings.join(" ") : undefined,
    log: journal.length > 0 ? journal : undefined,
  };
}
