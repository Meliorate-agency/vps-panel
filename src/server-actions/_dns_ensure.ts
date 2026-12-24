import "server-only";

import { agent } from "@/lib/agent";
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
