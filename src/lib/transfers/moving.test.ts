import assert from "node:assert/strict";
import fs from "node:fs";
import nodeModule, { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { cleanCheck, cleanManifest, cleanResults } from "./clean";

const empty = pathToFileURL(createRequire(path.join(process.cwd(), "package.json")).resolve("next/dist/compiled/server-only/empty.js")).href;
type Resolve = (specifier: string, context: unknown, next: (specifier: string, context: unknown) => unknown) => unknown;
const resolve: Resolve = (specifier, context, next) =>
  specifier === "server-only" ? { url: empty, format: "commonjs", shortCircuit: true } : next(specifier, context);
(nodeModule as unknown as { registerHooks: (hooks: { resolve: Resolve }) => void }).registerHooks({ resolve });

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "panel-moving-"));
process.env.PANEL_DB_PATH = path.join(dir, "panel.db");
process.env.JWT_SECRET = "test-secret-test-secret-test-secret";
process.env.AGENT_TOKEN = "test";
process.env.AGENT_SOCKET = path.join(dir, "none.sock");
test.after(() => fs.rmSync(dir, { recursive: true, force: true }));

const load = async () => ({
  agent: (await import("../agent")).agent,
  AgentError: (await import("../agent")).AgentError,
  PeerError: (await import("../networks/peer")).PeerError,
  db: (await import("../db")).db,
  store: await import("./store"),
  flow: await import("./flow"),
  cutover: await import("./cutover"),
  links: await import("../serverSnapshots/links"),
  privacy: await import("../privacy"),
});

const ID = "abcdefghij0123456789";

function manifest(extra: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    kind: "vps-panel-transfer",
    id: ID,
    apps: [{ name: "shop", port: 3000, subdomain: "shop.example.com", bytes: 5, row: { x: 1 } }],
    zones: [{ name: "example.com", records: 3 }],
    ...extra,
  };
}

test("an item list keeps its known fields and refuses fields of another type", () => {
  const m = cleanManifest(manifest());
  assert.ok(typeof m !== "string");
  assert.equal(m.apps[0].name, "shop");
  assert.deepEqual(m.apps[0].row, { x: 1 });
  assert.deepEqual(m.warnings, []);
  assert.deepEqual(m.mail, []);
  for (const bad of [
    manifest({ warnings: 5 }),
    manifest({ warnings: [{}] }),
    manifest({ apps: [{ name: {} }] }),
    manifest({ apps: ["shop"] }),
    manifest({ sites: [{ domain: "a\nb" }] }),
    manifest({ postgres: [{ name: "db", roles: "root" }] }),
    manifest({ total_bytes: "9" }),
    manifest({ id: "x" }),
    null,
  ]) {
    assert.equal(typeof cleanManifest(bad), "string");
  }
  const sync = cleanManifest({ kind: "vps-panel-transfer", id: ID, mail: [{ name: "example.com" }], sync_since: 1 });
  assert.ok(typeof sync !== "string" && sync.mail[0].mailboxes.length === 0 && sync.sync_since === 1);
});

test("a check and results from the other server are kept only as plain text", () => {
  assert.equal(cleanCheck({ general: 1 }), null);
  const c = cleanCheck({ general: 5, items: [{ kind: "app", name: "a", level: "x", message: "m" }, { name: {} }], can_accept: 1 });
  assert.deepEqual(c, { general: [], items: [{ kind: "app", name: "a", level: "warn", message: "m", new_port: null }], can_accept: false, free_bytes: null });
  assert.deepEqual(cleanResults({ results: { "app:a": "installed", b: {} }, skipped: [], notes: ["n", 5] }), {
    results: { "app:a": "installed" },
    skipped: {},
    notes: ["n"],
  });
  assert.deepEqual(cleanResults("x"), { results: {}, skipped: {}, notes: [] });
});

test("a stored row that cannot be read is still listed", async () => {
  const { db, store } = await load();
  db()
    .prepare(
      `INSERT INTO transfers (id, direction, network_id, peer_key, peer_name, peer_url, manifest_json, check_json, results_json, state, created_at, updated_at)
       VALUES (?, 'in', 'n', 'k', 'Other', 'https://b.example', ?, '{"items":[],"general":5}', '{"notes":4}', 'pending', ?, ?)`,
    )
    .run("badbadbadbadbadbad00", JSON.stringify(manifest({ id: "badbadbadbadbadbad00", warnings: 5 })), Date.now(), Date.now());
  const v = store.toView(store.getTransfer("badbadbadbadbadbad00", "in")!);
  assert.deepEqual([v.items, v.warnings, v.notes, v.check?.general], [[], [], [], []]);
});

test("the answer of the other server tells what state the transfer is in there", async () => {
  const { flow, PeerError } = await load();
  assert.equal(flow.stateThere(new PeerError("this transfer is pulling here", 409, null)), "pulling");
  assert.equal(flow.stateThere(new PeerError("this transfer is discarded here", 409, null)), "discarded");
  assert.equal(flow.stateThere(new PeerError("another transfer is running", 409, null)), null);
  assert.equal(flow.stateThere(new PeerError("no answer in time", 0, null)), null);
});

async function doneTransfer(id: string, cutover: Record<string, unknown>, results: unknown = null) {
  const { store, db } = await load();
  const m = cleanManifest(manifest({ id, source: { ipv4: "192.0.2.1" } }));
  assert.ok(typeof m !== "string");
  store.insertTransfer({
    id, direction: "out", networkId: "n", peerKey: "k", peerName: "Other", peerUrl: "https://b.example",
    selection: null, manifest: m, check: null, state: "done", createdBy: null, expiresAt: null,
  });
  store.updateTransfer(id, "out", { cutover_json: JSON.stringify(cutover), results_json: results ? JSON.stringify(results) : null });
  db();
  return store.getTransfer(id, "out")!;
}

test("records that cannot be read stop the change and stay listed for the way back", async () => {
  const { agent, AgentError, store, cutover } = await load();
  const change = { id: 7, zone: "example.com", name: "example.com", type: "A", from: "192.0.2.1", to: "192.0.2.2" };
  const row = await doneTransfer("cutcutcutcutcutcut00", { ipv4: "192.0.2.2", dns: [change] });
  agent.dns.listZones = async () => [{ name: "example.com" }] as never;
  agent.dns.listRecords = async () => {
    throw new AgentError(500, "{}");
  };
  await assert.rejects(cutover.pointDns(row.id, null), /could not be read, so nothing was changed/);
  await assert.rejects(cutover.pointDnsBack(row.id, null), /could not be changed back/);
  assert.deepEqual(store.parseCutover(store.getTransfer(row.id, "out")!).dns, [change]);
  const seen: string[] = [];
  agent.dns.listRecords = async () => [{ id: 7, name: "example.com", type: "A", content: "192.0.2.2" }] as never;
  agent.dns.updateRecord = async (_id: number, r: { content?: string }) => {
    seen.push(r.content ?? "");
    return {} as never;
  };
  assert.equal(await cutover.pointDnsBack(row.id, null), 1);
  assert.deepEqual(seen, ["192.0.2.1"]);
  assert.deepEqual(store.parseCutover(store.getTransfer(row.id, "out")!).dns, []);
});

test("the automatic redirect is tried again later and stops after a person points back", async () => {
  const { store, cutover } = await load();
  const c = { ...store.EMPTY_CUTOVER, autoDns: true, ipv4: "192.0.2.2" };
  assert.equal(cutover.redirectDue(c, 1e12), true);
  assert.equal(cutover.redirectDue({ ...c, autoDnsTries: 1, autoDnsTriedAt: 1e12 }, 1e12 + 60_000), false);
  assert.equal(cutover.redirectDue({ ...c, autoDnsTries: 1, autoDnsTriedAt: 1e12 }, 1e12 + 300_000), true);
  assert.equal(cutover.redirectDue({ ...c, autoDnsAt: 5 }, 1e12), false);
  assert.equal(cutover.redirectDue({ ...c, dnsBackAt: 5 }, 1e12), false);
});

test("only items that arrived on the other server are removed here", async () => {
  const { cutover } = await load();
  const some = await doneTransfer("rmrmrmrmrmrmrmrmrm00", {}, { results: { "zone:example.com": "installed" }, skipped: {}, notes: [] });
  const m = cutover.removalManifest(some, true);
  assert.deepEqual([m.apps.length, m.zones.length], [0, 1]);
  const old = await doneTransfer("rmrmrmrmrmrmrmrmrm01", {});
  assert.equal(cutover.removalManifest(old, true).apps.length, 1);
});

test("the address that used a link is forgotten a week after the link ended", async () => {
  const { links, db } = await load();
  const now = Date.now();
  const day = 24 * 3600_000;
  const make = (snapshot: string) => {
    const l = links.createLink(snapshot, 24, null);
    links.bindClient(l.id, "client-client-client", "192.0.2.9");
    return l.id;
  };
  const [ended, fresh, open] = [make("xfer-a"), make("s-b"), make("s-c")];
  db().prepare(`UPDATE snapshot_links SET completed_at = ? WHERE id = ?`).run(now - 8 * day, ended);
  db().prepare(`UPDATE snapshot_links SET revoked_at = ? WHERE id = ?`).run(now - 2 * day, fresh);
  assert.equal(links.forgetOldAddresses(now), 1);
  assert.deepEqual([ended, fresh, open].map((id) => links.getLink(id)?.claimed_ip), [null, "192.0.2.9", "192.0.2.9"]);
});

test("a person is found in every spelling the panel stores", async () => {
  const { privacy, db } = await load();
  const subject = (kind: string, v: string) => {
    const s = privacy.parseSubject(kind, v);
    assert.ok(!("error" in s));
    return s;
  };
  assert.equal(subject("ip", "::ffff:192.0.2.7").value, "192.0.2.7");
  assert.equal(subject("ip", "::FFFF:C000:0207").value, "192.0.2.7");
  const hit = (s: ReturnType<typeof subject>, text: string) => privacy.subjectMatcher(s).has(text);
  const ann = subject("email", "ann@example.com");
  for (const t of ["?u=ann%40example.com", "to%3Aann@example.com", "'ann@example.com'"]) assert.ok(hit(ann, t), t);
  for (const t of ["mary%2Eann%40example.com", "d'ann@example.com", "d%27ann@example.com", "joann@example.com"]) assert.ok(!hit(ann, t), t);
  const v4 = subject("ip", "203.0.113.5");
  for (const t of ["%20203.0.113.5", "::ffff:203.0.113.5"]) assert.ok(hit(v4, t), t);
  for (const t of ["%31203.0.113.5", "203.0.113.55", "203.0.113.5.6"]) assert.ok(!hit(v4, t), t);
  const v6 = subject("ip", "2001:db8::1");
  for (const t of ["curl 2001:db8:0:0:0:0:0:1", "[2001:0DB8::1]:443", "ip%3D2001%3Adb8%3A%3A1", "from 2001:db8::1."]) assert.ok(hit(v6, t), t);
  for (const t of ["2001:db8::10", "12001:db8::1", "2001:db8::1:2"]) assert.ok(!hit(v6, t), t);
  assert.equal(privacy.subjectMatcher(v6).replace("a 2001:db8:0::1, b", "X").text, "a X, b");
  for (const e of ["ann@example.com", "totp:ann@example.com", "transfer-send:ann@example.com", "server-reset:Ann@example.com", "joann@example.com"]) {
    db().prepare(`INSERT INTO login_attempts (ip, email, success) VALUES ('192.0.2.1', ?, 0)`).run(e);
  }
  db().prepare(`INSERT INTO audit_log (action, result, message) VALUES ('cron.create', 'ok', 'ping 2001:db8:0:0:0:0:0:1')`).run();
  const r = await privacy.eraseSubject("email", "ann@example.com", ["panel_logins"], null);
  assert.ok(r.ok && r.results[0].changed === 4);
  const a = await privacy.eraseSubject("ip", "2001:db8::1", ["panel_audit"], null);
  assert.ok(a.ok && a.results[0].changed === 1);
});
