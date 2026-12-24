"use server";

import { revalidatePath } from "next/cache";
import { redirect } from "next/navigation";
import {
  agent,
  AgentError,
  type CreateRecord,
  type ReconcileZoneResp,
  type SiteListEntry,
  type UpdateRecord,
} from "@/lib/agent";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { db } from "@/lib/db";
import { getServerAddress } from "@/lib/serverAddress";

export type ActionResult<T = undefined> =
  | { ok: true; data?: T }
  | { ok: false; error: string };

export async function deleteZoneAction(zone: string): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await agent.dns.deleteZone(zone);
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "dns.zones.delete", target: zone, result: "error", message: msg });
    return { ok: false, error: msg };
  }
  db().prepare(`DELETE FROM domains WHERE name = ?`).run(zone);
  writeAudit({ actorId: s.userId, action: "dns.zones.delete", target: zone, result: "ok" });
  revalidatePath("/domains");
  revalidatePath(`/domains/${encodeURIComponent(zone)}`);
  return { ok: true };
}

function isDuplicateZoneError(msg: string): boolean {
  return msg.includes("Duplicate entry") && msg.includes("name_index");
}

export async function enableZoneAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const name = String(fd.get("zone") ?? "").trim().toLowerCase();
  if (!name) return { ok: false, error: "zone name required" };
  try {
    const addr = await getServerAddress();
    const seedIp = addr.ip ?? undefined;
    await agent.dns.createZone(name, seedIp);
    db().prepare(`INSERT OR IGNORE INTO domains (name) VALUES (?)`).run(name);
    writeAudit({ actorId: s.userId, action: "dns.zones.create", target: name, result: "ok" });
    revalidatePath("/domains");
    revalidatePath(`/domains/${encodeURIComponent(name)}`);
    return { ok: true };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    if (isDuplicateZoneError(msg)) {
      db().prepare(`INSERT OR IGNORE INTO domains (name) VALUES (?)`).run(name);
      writeAudit({
        actorId: s.userId,
        action: "dns.zones.adopt",
        target: name,
        result: "ok",
        message: "fallback from enable: zone already in PowerDNS",
      });
      revalidatePath("/domains");
      revalidatePath(`/domains/${encodeURIComponent(name)}`);
      return { ok: true };
    }
    writeAudit({ actorId: s.userId, action: "dns.zones.create", target: name, result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

export async function adoptZoneAction(zone: string): Promise<ActionResult> {
  const s = await requireAdmin();
  const name = zone.trim().toLowerCase();
  let exists: boolean;
  try {
    exists = (await agent.dns.listZones()).some((z) => z.name === name);
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "dns.zones.adopt", target: name, result: "error", message: msg });
    return { ok: false, error: `The DNS zones on this server could not be read, so nothing was changed: ${msg}` };
  }
  if (!exists) {
    writeAudit({
      actorId: s.userId,
      action: "dns.zones.adopt",
      target: name,
      result: "error",
      message: "zone not present in PowerDNS",
    });
    return { ok: false, error: "zone not present in PowerDNS" };
  }
  db().prepare(`INSERT OR IGNORE INTO domains (name) VALUES (?)`).run(name);
  writeAudit({ actorId: s.userId, action: "dns.zones.adopt", target: name, result: "ok" });
  revalidatePath("/domains");
  revalidatePath(`/domains/${encodeURIComponent(name)}`);
  return { ok: true };
}

export async function adoptZoneActionForm(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const name = String(fd.get("zone") ?? "").trim().toLowerCase();
  if (!name) return { ok: false, error: "zone name required" };
  return adoptZoneAction(name);
}

export async function reconcileZoneAction(
  zone: string,
): Promise<ActionResult<ReconcileZoneResp>> {
  const s = await requireAdmin();
  try {
    const result = await agent.dns.reconcileZone(zone);
    writeAudit({
      actorId: s.userId,
      action: "dns.zones.reconcile",
      target: zone,
      result: "ok",
      message: `+${result.added.length} -${result.removed?.length ?? 0} ~${result.updated.length} =${result.unchanged.length} extras:${result.non_standard_extras.length}`,
    });
    revalidatePath(`/domains/${encodeURIComponent(zone)}`);
    return { ok: true, data: result };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "dns.zones.reconcile",
      target: zone,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export async function deleteDomainAction(zone: string): Promise<ActionResult> {
  const s = await requireAdmin();
  const target = zone.trim().toLowerCase();

  const boundApps = db()
    .prepare(
      `SELECT name, subdomain FROM apps
        WHERE subdomain = ? OR subdomain LIKE ? ESCAPE '\\'`,
    )
    .all(target, `%.${target.replace(/[%_]/g, "\\$&")}`) as {
    name: string;
    subdomain: string;
  }[];
  if (boundApps.length > 0) {
    const list = boundApps.map((a) => `${a.subdomain} (app ${a.name})`).join(", ");
    redirect(
      `/domains?error=${encodeURIComponent(
        `${target} still routes to an app: ${list}. Remove the domain on the app page first.`,
      )}`,
    );
  }

  const trackedSites = db()
    .prepare(
      `SELECT domain FROM sites WHERE domain = ? OR domain LIKE ? ESCAPE '\\'`,
    )
    .all(target, `%.${target.replace(/[%_]/g, "\\$&")}`) as { domain: string }[];

  let agentVhosts: SiteListEntry[];
  try {
    agentVhosts = await agent.sites.list();
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "domain.delete_cascade",
      target,
      result: "error",
      message: `sites could not be listed: ${msg}`,
    });
    return {
      ok: false,
      error: `The sites on this server could not be read, so nothing was deleted: ${msg}`,
    };
  }
  const agentManaged = agentVhosts
    .filter((v) => v.domain === target || v.domain.endsWith(`.${target}`))
    .filter((v) => v.kind === "site" || v.kind === "external")
    .map((v) => v.domain);

  const allDomains = Array.from(
    new Set<string>([...trackedSites.map((r) => r.domain), ...agentManaged]),
  );

  let siteResult: "deleted" | "missing" | "error" = "missing";
  let sitesDeleted = 0;
  const removed: string[] = [];
  let warning: string | undefined;
  const alreadyRemoved = () =>
    removed.length > 0 ? ` (already removed: ${removed.join(", ")})` : "";
  for (const domain of allDomains) {
    try {
      const deleted = await agent.sites.delete(domain);
      warning = deleted.warning;
      siteResult = "deleted";
      sitesDeleted += 1;
      removed.push(domain);
    } catch (e) {
      if (e instanceof AgentError && e.status === 404) {
      } else {
        const msg = e instanceof Error ? e.message : String(e);
        writeAudit({
          actorId: s.userId,
          action: "domain.delete_cascade",
          target,
          result: "error",
          message: `sites_deleted=${sitesDeleted} site ${domain}: ${msg}`,
        });
        revalidatePath("/domains");
        return { ok: false, error: `Could not remove the site ${domain}: ${msg}${alreadyRemoved()}` };
      }
    }
    db().prepare(`DELETE FROM sites WHERE domain = ?`).run(domain);
    db().prepare(`DELETE FROM redirects WHERE domain = ?`).run(domain);
  }

  let dnsResult: "deleted" | "missing" | "error" = "missing";
  try {
    await agent.dns.deleteZone(target);
    dnsResult = "deleted";
  } catch (e) {
    if (e instanceof AgentError && e.status === 404) {
      dnsResult = "missing";
    } else {
      const msg = e instanceof Error ? e.message : String(e);
      writeAudit({
        actorId: s.userId,
        action: "domain.delete_cascade",
        target,
        result: "error",
        message: `sites_deleted=${sitesDeleted} site=${siteResult} dns zone: ${msg}`,
      });
      revalidatePath("/domains");
      return { ok: false, error: `Could not remove the DNS zone ${target}: ${msg}${alreadyRemoved()}` };
    }
  }

  db()
    .prepare(
      `DELETE FROM sites WHERE domain = ? OR domain LIKE ? ESCAPE '\\'`,
    )
    .run(target, `%.${target.replace(/[%_]/g, "\\$&")}`);
  db()
    .prepare(
      `DELETE FROM redirects WHERE domain = ? OR domain LIKE ? ESCAPE '\\'`,
    )
    .run(target, `%.${target.replace(/[%_]/g, "\\$&")}`);
  db().prepare(`DELETE FROM domains WHERE name = ?`).run(target);

  writeAudit({
    actorId: s.userId,
    action: "domain.delete_cascade",
    target,
    result: "ok",
    message: `sites_deleted=${sitesDeleted} site=${siteResult} dns=${dnsResult}${warning ? ` ${warning}` : ""}`,
  });
  revalidatePath("/domains");
  revalidatePath(`/domains/${encodeURIComponent(target)}`);
  if (warning) redirect(`/domains?warning=${encodeURIComponent(warning)}`);
  return { ok: true };
}

export async function signZoneAction(zone: string): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await agent.dns.signZone(zone);
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "dns.zones.sign", target: zone, result: "error", message: msg });
    return { ok: false, error: msg };
  }
  db().prepare(`UPDATE domains SET dnssec = 1 WHERE name = ?`).run(zone);
  writeAudit({ actorId: s.userId, action: "dns.zones.sign", target: zone, result: "ok" });
  revalidatePath(`/domains/${encodeURIComponent(zone)}`);
  return { ok: true };
}

export async function createRecordAction(
  zone: string,
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const body: CreateRecord = {
    name: String(fd.get("name") ?? "").trim(),
    type: String(fd.get("type") ?? "A").trim().toUpperCase(),
    content: String(fd.get("content") ?? "").trim(),
    ttl: fd.get("ttl") ? Number(fd.get("ttl")) : undefined,
    prio: Number(fd.get("prio") ?? 0),
  };
  try {
    await agent.dns.createRecord(zone, body);
    writeAudit({ actorId: s.userId, action: "dns.records.create", target: `${zone}/${body.name}/${body.type}`, request: body, result: "ok" });
    revalidatePath(`/domains/${encodeURIComponent(zone)}`);
    return { ok: true };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function updateRecordAction(
  zone: string,
  id: number,
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const rawPrio = fd.get("prio");
  const rawName = fd.get("name");
  const submittedType =
    fd.get("type") !== null ? String(fd.get("type")).trim().toUpperCase() : "";
  const originalType = String(fd.get("original_type") ?? "").trim().toUpperCase();
  const changedType =
    submittedType !== "" && submittedType !== originalType ? submittedType : undefined;
  const body: UpdateRecord = {
    content: fd.get("content") ? String(fd.get("content")) : undefined,
    ttl: fd.get("ttl") ? Number(fd.get("ttl")) : undefined,
    disabled: fd.get("disabled") === "on" ? true : fd.get("disabled") === "off" ? false : undefined,
    prio:
      rawPrio !== null && String(rawPrio).trim() !== ""
        ? Number(rawPrio)
        : undefined,
    name: rawName !== null ? String(rawName).trim() : undefined,
    type: changedType,
  };
  try {
    await agent.dns.updateRecord(id, body);
    writeAudit({ actorId: s.userId, action: "dns.records.update", target: `${zone}/#${id}`, request: body, result: "ok" });
    revalidatePath(`/domains/${encodeURIComponent(zone)}`);
    return { ok: true };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "dns.records.update", target: `${zone}/#${id}`, request: body, result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

export async function deleteRecordAction(zone: string, id: number): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await agent.dns.deleteRecord(id);
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "dns.records.delete", target: `${zone}/#${id}`, result: "error", message: msg });
    return { ok: false, error: msg };
  }
  writeAudit({ actorId: s.userId, action: "dns.records.delete", target: `${zone}/#${id}`, result: "ok" });
  revalidatePath(`/domains/${encodeURIComponent(zone)}`);
  return { ok: true };
}
