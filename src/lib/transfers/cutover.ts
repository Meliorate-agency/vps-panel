import "server-only";
import { Resolver } from "node:dns/promises";
import { agent, AgentError, type RecordRow } from "../agent";
import { writeAudit } from "../audit";
import { TransferError, errText } from "./flow";
import { ACTIVE_OUT, arrived, getTransfer, movedNames, parseCutover, parseManifest, parseResults, rowsInState, updateTransfer, type TransferRow } from "./store";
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
  wholeZones: string[] = [],
): { changes: DnsChange[]; missing: string[] } {
  const wanted = new Set(names.map(bare));
  const whole = new Set(wholeZones.map(bare));
  const changes: DnsChange[] = [];
  const touched = new Set<string>();
  for (const { zone, rows } of records) {
    for (const r of rows) {
      const name = bare(r.name);
      if ((!wanted.has(name) && !whole.has(bare(zone))) || r.disabled) continue;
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

export function movedZones(m: TransferManifest, skipped: Record<string, string>): string[] {
  return m.zones.filter((z) => skipped[`zone:${z.name}`] === undefined).map((z) => bare(z.name));
}

export async function pointDns(id: string, actorId: number | null, auto = false): Promise<{ changed: number; missing: string[] }> {
  const row = doneRow(id);
  const c = parseCutover(row);
  if (c.removedAt) throw new TransferError("the items were removed from this server already");
  if (!c.ipv4 && !c.ipv6) throw new TransferError("the other server's address is not known yet; wait a few seconds and try again");
  const m = parseManifest(row);
  const skipped = parseResults(row).skipped;
  const names = movedNames(m, skipped);
  const zones = (await agent.dns.listZones().catch((e) => {
    throw new TransferError(errText(e));
  })).map((z) => z.name);
  const whole = movedZones(m, skipped).filter((z) => zones.some((h) => bare(h) === z));
  const scan = new Set<string>(whole);
  for (const n of names) {
    const z = zoneFor(n, zones);
    if (z) scan.add(z);
  }
  const records: { zone: string; rows: RecordRow[] }[] = [];
  for (const z of scan) {
    const rows = await agent.dns.listRecords(z).catch((e) => {
      throw new TransferError(`the DNS records of ${z} could not be read, so nothing was changed: ${errText(e)}`);
    });
    records.push({ zone: z, rows });
  }
  const { changes, missing } = planDns(names, records, m.source, { ipv4: c.ipv4, ipv6: c.ipv6 }, whole);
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
  const now = parseCutover(getTransfer(id, "out") ?? row);
  const keep = now.dns.filter((x) => !done.some((d) => d.id === x.id));
  if (done.length || !errors.length) save(row, { ...now, dns: [...keep, ...done], dnsAt: Date.now(), dnsBackAt: null });
  writeAudit({
    actorId,
    action: "transfer.point_dns",
    target: row.peer_url,
    request: done.map((d) => `${d.name} ${d.type} ${d.from} -> ${d.to}`),
    result: errors.length ? "error" : "ok",
    message: `transfer ${id}: ${auto ? "redirect until the name servers change: " : ""}${done.length} record(s) now point at ${row.peer_name}${errors.length ? `; failed: ${errors.join("; ")}` : ""}`,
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
  const unread = new Set<string>();
  for (const z of new Set(c.dns.map((d) => d.zone))) {
    try {
      for (const r of await agent.dns.listRecords(z)) current.set(r.id, r);
    } catch (e) {
      if (!(e instanceof AgentError && e.status === 404)) unread.add(z);
    }
  }
  for (const ch of c.dns) {
    if (unread.has(ch.zone)) {
      left.push(ch);
      continue;
    }
    const now = current.get(ch.id);
    if (!now || now.content !== ch.to) continue;
    try {
      await agent.dns.updateRecord(ch.id, { content: ch.from });
      back++;
    } catch {
      left.push(ch);
    }
  }
  save(row, { ...parseCutover(getTransfer(id, "out") ?? row), dns: left, dnsBackAt: Date.now() });
  writeAudit({ actorId, action: "transfer.point_dns_back", target: row.peer_url, result: left.length ? "error" : "ok", message: `transfer ${id}: ${back} record(s) point at this server again` });
  if (left.length) throw new TransferError(`${left.length} record(s) could not be changed back; try again`);
  return back;
}

export function removalManifest(row: TransferRow, withZones: boolean): TransferManifest {
  const m = parseManifest(row);
  const results = parseResults(row);
  const ok = (kind: string, name: string) => arrived(results, kind, name);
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

export function removalEnd(status: string): "done" | "failed" | null {
  if (status === "succeeded") return "done";
  return status === "failed" || status === "missing" ? "failed" : null;
}

export async function removeFromOld(id: string, withZones: boolean, actorId: number | null): Promise<string> {
  const row = doneRow(id);
  const c = parseCutover(row);
  if (c.removedAt) throw new TransferError("the removal ran already");
  if (c.removeState === "running") throw new TransferError("the removal is still running");
  const m = removalManifest(row, withZones);
  let taskId: string;
  try {
    taskId = (await agent.transfers.remove(m)).task_id;
  } catch (e) {
    throw new TransferError(errText(e));
  }
  save(row, { ...c, removeTaskId: taskId, removeState: "running", removedAt: null });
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

export async function setRedirect(id: string, on: boolean, actorId: number | null, via = "panel"): Promise<{ state: string; redirect: boolean; changed: number }> {
  const row = getTransfer(id, "out");
  if (!row || row.kind !== "transfer") throw new TransferError("no outgoing transfer with that id");
  const m = parseManifest(row);
  const zones = row.state === "done" ? movedZones(m, parseResults(row).skipped) : m.zones.map((z) => z.name);
  if (on && !zones.length) throw new TransferError("this transfer moves no DNS zone");
  const c = parseCutover(row);
  let changed = 0;
  if (ACTIVE_OUT.includes(row.state)) {
    updateTransfer(id, "out", { cutover_json: JSON.stringify({ ...c, autoDns: on }) }, ACTIVE_OUT);
  } else if (row.state === "done") {
    if (on) {
      changed = (await pointDns(id, actorId, true)).changed;
      const fresh = getTransfer(id, "out")!;
      save(fresh, { ...parseCutover(fresh), autoDns: true, autoDnsAt: Date.now(), autoDnsError: null });
    } else {
      if (c.dns.length) changed = await pointDnsBack(id, actorId);
      const fresh = getTransfer(id, "out")!;
      save(fresh, { ...parseCutover(fresh), autoDns: false });
    }
  } else {
    throw new TransferError(`the transfer is ${row.state}`);
  }
  writeAudit({
    actorId,
    action: "transfer.redirect_dns",
    target: row.peer_url,
    result: "ok",
    message: `transfer ${id}: redirect until the name servers change ${on ? "on" : "off"} (${via})${changed ? `, ${changed} record(s) changed` : ""}`,
  });
  return { state: row.state, redirect: on, changed };
}

const NS_CHECK_MS = 15 * 60 * 1000;
const REDIRECT_TRIES = 12;
const REDIRECT_WAIT_MS = 5 * 60 * 1000;

export function redirectDue(c: CutoverState, now: number): boolean {
  if (!c.autoDns || c.autoDnsAt || c.dnsBackAt || c.removedAt || c.removeState === "running" || !(c.ipv4 || c.ipv6)) return false;
  return now - (c.autoDnsTriedAt ?? 0) >= REDIRECT_WAIT_MS * c.autoDnsTries;
}

export function delegatedTo(found: string[], ns: string[]): boolean {
  const want = new Set(ns.map(bare));
  return found.length > 0 && found.every((n) => want.has(bare(n)));
}

async function lookupNs(zone: string): Promise<string[]> {
  const r = new Resolver({ timeout: 5000, tries: 2 });
  r.setServers(["1.1.1.1", "8.8.8.8"]);
  return r.resolveNs(zone).catch(() => []);
}

async function autoRedirect(row: TransferRow): Promise<void> {
  let error: string | null = null;
  try {
    await pointDns(row.id, null, true);
  } catch (e) {
    error = errText(e);
  }
  const fresh = getTransfer(row.id, "out");
  if (!fresh) return;
  const c = parseCutover(fresh);
  const tries = c.autoDnsTries + 1;
  const now = Date.now();
  save(fresh, { ...c, autoDnsAt: !error || tries >= REDIRECT_TRIES ? now : null, autoDnsError: error, autoDnsTries: tries, autoDnsTriedAt: now });
}

async function watchNs(row: TransferRow, zones: string[]): Promise<void> {
  const c = parseCutover(row);
  const moved = new Set(c.nsMoved);
  for (const z of zones) {
    if (!moved.has(z) && delegatedTo(await lookupNs(z), c.ns)) moved.add(z);
  }
  const fresh = getTransfer(row.id, "out");
  if (fresh) save(fresh, { ...parseCutover(fresh), nsCheckedAt: Date.now(), nsMoved: [...moved].sort() });
  const added = [...moved].filter((z) => !c.nsMoved.includes(z));
  if (added.length) {
    writeAudit({
      actorId: null,
      action: "transfer.ns_moved",
      target: row.peer_url,
      result: "ok",
      message: `transfer ${row.id}: the registrar now points ${added.join(", ")} at ${row.peer_name}'s name servers`,
    });
  }
}

export async function tickCutover(): Promise<void> {
  for (const row of rowsInState("out", ["done"])) {
    if (row.kind !== "transfer") continue;
    const c = parseCutover(row);
    if (redirectDue(c, Date.now())) {
      await autoRedirect(row);
      continue;
    }
    const zones = movedZones(parseManifest(row), parseResults(row).skipped);
    const waiting = zones.filter((z) => !c.nsMoved.includes(z));
    if (c.dns.length && c.ns.length && waiting.length && !c.removedAt && c.removeState !== "running" && Date.now() - (c.nsCheckedAt ?? 0) > NS_CHECK_MS) {
      await watchNs(row, waiting);
    }
    if (c.removeState !== "running" || !c.removeTaskId) continue;
    const end = removalEnd(
      await agent.tasks.get(c.removeTaskId).then(
        (t) => t.status,
        (e) => (e instanceof AgentError && e.status === 404 ? "missing" : "unknown"),
      ),
    );
    if (!end) continue;
    const fresh = getTransfer(row.id, "out");
    if (fresh) save(fresh, { ...parseCutover(fresh), removeState: end, removedAt: end === "done" ? Date.now() : null });
  }
}
