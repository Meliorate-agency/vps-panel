import "server-only";

import { agent, type RecordRow } from "@/lib/agent";
import { writeAudit } from "@/lib/audit";
import { db } from "@/lib/db";
import { getServerAddress } from "@/lib/serverAddress";

export async function findParentManagedZone(
  domain: string,
  zoneNames: Set<string>,
): Promise<string | null> {
  const labels = domain.split(".");
  for (let i = 1; i < labels.length; i++) {
    const candidate = labels.slice(i).join(".");
    if (zoneNames.has(candidate)) return candidate;
  }
  return null;
}

export type SubdomainRecords = { zone: string; records: RecordRow[] };

export async function subdomainAddressRecords(domain: string): Promise<SubdomainRecords | null> {
  const zones = await agent.dns.listZones().catch(() => []);
  const zoneNames = new Set(zones.map((z) => z.name));
  if (zoneNames.has(domain)) return null;
  const zone = await findParentManagedZone(domain, zoneNames);
  if (!zone) return null;
  const all = await agent.dns.listRecords(zone).catch(() => [] as RecordRow[]);
  const records = all.filter(
    (r) => r.name === domain && (r.type === "A" || r.type === "AAAA"),
  );
  return records.length > 0 ? { zone, records } : null;
}

export async function restoreSubdomainRecords(
  actorId: number,
  domain: string,
  saved: SubdomainRecords,
): Promise<string | null> {
  try {
    const now = await agent.dns.listRecords(saved.zone);
    const missing = saved.records.filter(
      (r) => !now.some((n) => n.name === r.name && n.type === r.type && n.content === r.content),
    );
    for (const r of missing) {
      const row = await agent.dns.createRecord(saved.zone, {
        name: r.name,
        type: r.type,
        content: r.content,
        ttl: r.ttl,
      });
      if (r.disabled) await agent.dns.updateRecord(row.id, { disabled: true });
    }
    if (missing.length > 0) {
      writeAudit({
        actorId,
        action: "dns.records.create",
        target: `${saved.zone}/${domain}`,
        result: "ok",
        message: `put back after the site was replaced: ${missing.map((r) => `${r.type} ${r.content}`).join(", ")}`,
      });
    }
    return null;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId,
      action: "dns.records.create",
      target: `${saved.zone}/${domain}`,
      result: "error",
      message: msg,
    });
    const wanted = saved.records.map((r) => `${r.type} ${r.content}`).join(", ");
    return `The DNS records of ${domain} (${wanted}) were removed with the old site and could not be put back: ${msg}. Add them on the ${saved.zone} zone page.`;
  }
}

export async function ensureDnsZone(
  actorId: number,
  domain: string,
  opts?: { ipv6?: boolean },
): Promise<string | null> {
  try {
    const zones = await agent.dns.listZones().catch(() => []);
    const zoneNames = new Set(zones.map((z) => z.name));

    if (zoneNames.has(domain)) {
      db().prepare(`INSERT OR IGNORE INTO domains (name) VALUES (?)`).run(domain);
      writeAudit({
        actorId,
        action: "dns.zones.create",
        target: domain,
        result: "ok",
        message: "already existed",
      });
      return null;
    }

    const parent = await findParentManagedZone(domain, zoneNames);
    if (parent) {
      const label = domain.slice(0, domain.length - parent.length - 1);
      const addr = await getServerAddress();
      const seedIp = addr.ip ?? undefined;
      let recordCreated = false;
      let warning: string | null = null;
      if (seedIp) {
        const existing = await agent.dns.listRecords(parent).catch(() => []);
        const fqdn = `${label}.${parent}`;
        const alreadyHas = existing.some(
          (r) => r.name === fqdn && r.type === "A" && r.content === seedIp,
        );
        const elsewhere = existing.filter(
          (r) => r.name === fqdn && (r.type === "A" || r.type === "CNAME") && r.content !== seedIp,
        );
        if (!alreadyHas && elsewhere.length > 0) {
          warning = `${fqdn} already points at ${elsewhere.map((r) => r.content).join(", ")}, so no record for this server was added. Change it on the ${parent} zone page if this server should serve it.`;
        } else if (!alreadyHas) {
          await agent.dns.createRecord(parent, {
            name: label,
            type: "A",
            content: seedIp,
            ttl: 3600,
          });
          recordCreated = true;
        }
      } else {
        warning = `No DNS record was added for ${domain}: this server's public IP address could not be found. Add an A record for it on the ${parent} zone page.`;
      }
      writeAudit({
        actorId,
        action: "dns.records.create",
        target: `${parent}/${label}/A`,
        result: "ok",
        message:
          warning ??
          (recordCreated
            ? `subdomain of managed zone '${parent}': added A record in parent instead of creating new zone`
            : `subdomain of managed zone '${parent}': A record already present in parent`),
      });
      return warning;
    }

    const addr = await getServerAddress();
    const seedIp = addr.ip ?? undefined;
    const zone = await agent.dns.createZone(domain, seedIp, { ipv6: opts?.ipv6 });
    db().prepare(`INSERT OR IGNORE INTO domains (name) VALUES (?)`).run(domain);
    writeAudit({
      actorId,
      action: "dns.zones.create",
      target: domain,
      result: "ok",
      message: zone?.ipv6 === undefined ? undefined : `ipv6 ${zone.ipv6 ? "on" : "off"}`,
    });
    return null;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId,
      action: "dns.zones.create",
      target: domain,
      result: "error",
      message: msg,
    });
    return `DNS for ${domain} was not set up: ${msg}`;
  }
}
