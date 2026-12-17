import "server-only";
import { agent, type RecordRow } from "../agent";
import { writeAudit } from "../audit";
import { TransferError, errText } from "./flow";
import { getTransfer, movedNames, parseCutover, parseManifest, parseResults, rowsInState, updateTransfer, type TransferRow } from "./store";
import type { CutoverState, DnsChange, TransferManifest } from "./types";

function doneRow(id: string): TransferRow {
  const row = getTransfer(id, "out");
  if (!row || row.kind !== "transfer" || row.state !== "done") throw new TransferError("only a finished transfer can be switched over");
  return row;
}

function save(row: TransferRow, c: CutoverState): void {
  updateTransfer(row.id, "out", { cutover_json: JSON.stringify(c) }, ["done"]);
}

function bare(name: string): string {
  return name.toLowerCase().replace(/\.$/, "");
}

export function zoneFor(name: string, zones: string[]): string | null {
  let best: string | null = null;
  for (const z of zones) {
    const zz = bare(z);
    if ((name === zz || name.endsWith(`.${zz}`)) && (!best || zz.length > best.length)) best = zz;
  }
  return best;
}

export function planDns(
  names: string[],
  records: { zone: string; rows: RecordRow[] }[],
  from: { ipv4: string | null; ipv6: string | null },
  to: { ipv4: string | null; ipv6: string | null },
): { changes: DnsChange[]; missing: string[] } {
  const wanted = new Set(names.map(bare));
  const changes: DnsChange[] = [];
  const touched = new Set<string>();
  for (const { zone, rows } of records) {
    for (const r of rows) {
      const name = bare(r.name);
      if (!wanted.has(name) || r.disabled) continue;
      if (r.type === "A" && from.ipv4 && to.ipv4 && r.content === from.ipv4) {
        changes.push({ id: r.id, zone, name, type: "A", from: r.content, to: to.ipv4 });
        touched.add(name);
      } else if (r.type === "AAAA" && from.ipv6 && to.ipv6 && r.content.toLowerCase() === from.ipv6.toLowerCase()) {
        changes.push({ id: r.id, zone, name, type: "AAAA", from: r.content, to: to.ipv6 });
        touched.add(name);
      }
    }
  }
  return { changes, missing: [...wanted].filter((n) => !touched.has(n)) };
}

export async function pointDns(id: string, actorId: number | null): Promise<{ changed: number; missing: string[] }> {
  const row = doneRow(id);
  const c = parseCutover(row);
  if (c.removedAt) throw new TransferError("the items were removed from this server already");
  if (!c.ipv4 && !c.ipv6) throw new TransferError("the other server's address is not known yet; wait a few seconds and try again");
  const m = parseManifest(row);
  const names = movedNames(m, parseResults(row).skipped);
  const zones = (await agent.dns.listZones().catch((e) => {
    throw new TransferError(errText(e));
  })).map((z) => z.name);
  const byZone = new Map<string, string[]>();
  for (const n of names) {
    const z = zoneFor(n, zones);
    if (z) byZone.set(z, [...(byZone.get(z) ?? []), n]);
  }
  const records: { zone: string; rows: RecordRow[] }[] = [];
  for (const z of byZone.keys()) {
    records.push({ zone: z, rows: await agent.dns.listRecords(z).catch(() => []) });
  }
  const { changes, missing } = planDns(names, records, m.source, { ipv4: c.ipv4, ipv6: c.ipv6 });
  const done: DnsChange[] = [];
  const errors: string[] = [];
  for (const ch of changes) {
    try {
      await agent.dns.updateRecord(ch.id, { content: ch.to });
      done.push(ch);
    } catch (e) {
      errors.push(`${ch.name} ${ch.type}: ${errText(e)}`);
    }
  }
  const keep = c.dns.filter((x) => !done.some((d) => d.id === x.id));
  save(row, { ...c, dns: [...keep, ...done], dnsAt: Date.now(), dnsBackAt: null });
  writeAudit({
    actorId,
    action: "transfer.point_dns",
    target: row.peer_url,
    request: done.map((d) => `${d.name} ${d.type} ${d.from} -> ${d.to}`),
    result: errors.length ? "error" : "ok",
    message: `transfer ${id}: ${done.length} record(s) now point at ${row.peer_name}${errors.length ? `; failed: ${errors.join("; ")}` : ""}`,
  });
  if (errors.length) throw new TransferError(`${done.length} record(s) changed, but: ${errors.join("; ")}`);
  return { changed: done.length, missing };
}

export async function pointDnsBack(id: string, actorId: number | null): Promise<number> {
  const row = doneRow(id);
  const c = parseCutover(row);
  if (!c.dns.length) throw new TransferError("no record was changed");
  const left: DnsChange[] = [];
  let back = 0;
  const current = new Map<number, RecordRow>();
  for (const z of new Set(c.dns.map((d) => d.zone))) {
    for (const r of await agent.dns.listRecords(z).catch(() => [])) current.set(r.id, r);
  }
  for (const ch of c.dns) {
    const now = current.get(ch.id);
    if (!now || now.content !== ch.to) continue;
    try {
      await agent.dns.updateRecord(ch.id, { content: ch.from });
      back++;
    } catch {
      left.push(ch);
    }
  }
  save(row, { ...c, dns: left, dnsBackAt: Date.now() });
  writeAudit({ actorId, action: "transfer.point_dns_back", target: row.peer_url, result: left.length ? "error" : "ok", message: `transfer ${id}: ${back} record(s) point at this server again` });
  if (left.length) throw new TransferError(`${left.length} record(s) could not be changed back`);
  return back;
}

export function removalManifest(row: TransferRow, withZones: boolean): TransferManifest {
  const m = parseManifest(row);
  const skipped = parseResults(row).skipped;
  const ok = (kind: string, name: string) => skipped[`${kind}:${name}`] === undefined;
  return {
    ...m,
    apps: m.apps.filter((a) => ok("app", a.name)),
    sites: m.sites.filter((s) => ok("site", s.domain)),
    zones: withZones ? m.zones.filter((z) => ok("zone", z.name)) : [],
    postgres: m.postgres.filter((d) => ok("postgres", d.name)),
    mariadb: m.mariadb.filter((d) => ok("mariadb", d.name)),
    mail: m.mail.filter((d) => ok("mail", d.name)),
    ssh_keys: m.ssh_keys.filter((k) => ok("ssh", `${k.user} ${k.fingerprint}`)),
    keypairs: m.keypairs.filter((k) => ok("keypair", k.name)),
  };
}

export async function removeFromOld(id: string, withZones: boolean, actorId: number | null): Promise<string> {
  const row = doneRow(id);
  const c = parseCutover(row);
  if (c.removedAt || c.removeState === "running") throw new TransferError("the removal ran already");
  const m = removalManifest(row, withZones);
  let taskId: string;
  try {
    taskId = (await agent.transfers.remove(m)).task_id;
  } catch (e) {
    throw new TransferError(errText(e));
  }
  save(row, { ...c, removeTaskId: taskId, removeState: "running" });
  writeAudit({
    actorId,
    action: "transfer.remove_source",
    target: row.peer_url,
    request: [
      ...m.apps.map((a) => `app:${a.name}`),
      ...m.sites.map((s) => `site:${s.domain}`),
      ...m.zones.map((z) => `zone:${z.name}`),
      ...m.postgres.map((d) => `postgres:${d.name}`),
      ...m.mariadb.map((d) => `mariadb:${d.name}`),
      ...m.mail.map((d) => `mail:${d.name}`),
    ],
    result: "ok",
    message: `transfer ${id}: removing the transferred items from this server (task ${taskId})`,
  });
  return taskId;
}

export async function tickCutover(): Promise<void> {
  for (const row of rowsInState("out", ["done"])) {
    if (row.kind !== "transfer") continue;
    const c = parseCutover(row);
    if (c.removeState !== "running" || !c.removeTaskId) continue;
    const t = await agent.tasks.get(c.removeTaskId).catch(() => null);
    if (t && (t.status === "pending" || t.status === "running")) continue;
    const ok = t?.status === "succeeded";
    save(row, { ...c, removeState: t ? (ok ? "done" : "failed") : "failed", removedAt: Date.now() });
  }
}
