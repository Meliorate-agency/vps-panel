import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import nodeModule, { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";
import type { TaskState } from "../agent";

const empty = pathToFileURL(createRequire(path.join(process.cwd(), "package.json")).resolve("next/dist/compiled/server-only/empty.js")).href;
type Resolve = (specifier: string, context: unknown, next: (specifier: string, context: unknown) => unknown) => unknown;
const resolve: Resolve = (specifier, context, next) =>
  specifier === "server-only" ? { url: empty, format: "commonjs", shortCircuit: true } : next(specifier, context);
(nodeModule as unknown as { registerHooks: (hooks: { resolve: Resolve }) => void }).registerHooks({ resolve });

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "panel-moving-flow-"));
process.env.PANEL_DB_PATH = path.join(dir, "panel.db");
process.env.JWT_SECRET = "test-secret-test-secret-test-secret";
process.env.AGENT_TOKEN = "test";
process.env.AGENT_SOCKET = path.join(dir, "none.sock");
process.env.PANEL_HOST = "a.example";
test.after(() => fs.rmSync(dir, { recursive: true, force: true }));

const PEER_URL = "https://192.0.2.2";
const pair = crypto.generateKeyPairSync("ed25519");
const PEER = String(pair.publicKey.export({ format: "jwk" }).x);

type Call = { step: string; body: Record<string, unknown> };
type Reply = { status?: number; json: Record<string, unknown> } | "lost";
const calls: Call[] = [];
let reply: (c: Call) => Reply = () => ({ json: { ok: true } });

const load = async () => {
  const { responseMessage, sha256 } = await import("../networks/protocol");
  const { nodeIdentity } = await import("../networks/identity");
  const { db } = await import("../db");
  const { agent, AgentError } = await import("../agent");
  globalThis.fetch = (async (url: string, init: { body: string; headers: Record<string, string> }) => {
    const c = { step: String(url).split("/").at(-1)!, body: JSON.parse(init.body) };
    calls.push(c);
    const r = reply(c);
    if (r === "lost") throw Object.assign(new Error("lost"), { cause: { code: "ECONNRESET" } });
    const raw = JSON.stringify(r.json);
    const nonce = Object.entries(init.headers).find(([k]) => k.toLowerCase().includes("nonce"))![1];
    const ts = String(Date.now());
    const names = Object.keys(init.headers);
    const header = (part: string) => names.find((n) => n.toLowerCase().endsWith(part))!;
    return new Response(raw, {
      status: r.status ?? 200,
      headers: {
        [header("key")]: PEER,
        [header("ts")]: ts,
        [header("sig")]: crypto.sign(null, Buffer.from(responseMessage(nonce, ts, sha256(raw))), pair.privateKey).toString("base64url"),
      },
    });
  }) as unknown as typeof fetch;
  const has = db().prepare(`SELECT 1 FROM networks WHERE id = 'net'`).get();
  if (!has) {
    db().prepare(`INSERT INTO networks (id, name, owner_key, roster_version, roster_json, roster_sig) VALUES ('net', 'Home', ?, 1, '{}', 's')`).run(PEER);
    for (const [key, name, url] of [[nodeIdentity().publicKey, "A", "https://a.example"], [PEER, "B", PEER_URL]]) {
      db().prepare(`INSERT INTO network_members (network_id, public_key, name, url, joined_at) VALUES ('net', ?, ?, ?, 1)`).run(key, name, url);
    }
  }
  return {
    agent, AgentError, db,
    store: await import("./store"),
    flow: await import("./flow"),
    links: await import("../serverSnapshots/links"),
    clean: await import("./clean"),
  };
};

type Loaded = Awaited<ReturnType<typeof load>>;
let made = 0;

function row(l: Loaded, direction: "in" | "out", state: string, patch: Parameters<typeof l.store.updateTransfer>[2] = {}): string {
  const id = `t${String(++made).padStart(19, "0")}`;
  const manifest = l.clean.cleanManifest({ kind: "vps-panel-transfer", id, zones: [{ name: "example.com" }] });
  assert.ok(typeof manifest !== "string");
  l.store.insertTransfer({
    id, direction, networkId: "net", peerKey: PEER, peerName: "B", peerUrl: PEER_URL,
    selection: null, manifest, check: null, state, createdBy: null, expiresAt: Date.now() + 3600_000,
  });
  l.store.updateTransfer(id, direction, patch);
  return id;
}

function stubTask(l: Loaded, status: TaskState["status"], finishedAt = Date.now()): void {
  l.agent.tasks.get = async (id: string) =>
    ({ id, kind: "x", status, started_at: "", finished_at: new Date(finishedAt).toISOString(), log: ["the last line"] }) as TaskState;
}

function reset(l: Loaded, answer: typeof reply): string[] {
  l.db().prepare(`DELETE FROM transfers`).run();
  calls.length = 0;
  reply = answer;
  const deleted: string[] = [];
  l.agent.transfers.deleteBundle = async (name: string) => {
    deleted.push(name);
    return { ok: true } as never;
  };
  return deleted;
}

test("a start that got no answer is sent again with the same link", async () => {
  const l = await load();
  reset(l, () => "lost");
  stubTask(l, "succeeded");
  const id = row(l, "out", "packing", { task_id: "t", passphrase: "p".repeat(30) });
  await l.flow.tickOut();
  assert.equal(l.store.getTransfer(id, "out")?.state, "packing");
  reply = () => ({ status: 409, json: { error: "this transfer is pulling here" } });
  await l.flow.tickOut();
  const after = l.store.getTransfer(id, "out")!;
  assert.equal(after.state, "installing");
  assert.equal(calls[0].body.url, calls[1].body.url);
  assert.equal(calls[0].body.secret, calls[1].body.secret);
  assert.equal(l.links.linkState(l.links.getLink(after.link_id!)!), "open");
  assert.equal(after.pull_secret, null);
});

test("a transfer the other server ended is ended here at once and its files are removed", async () => {
  const l = await load();
  const deleted = reset(l, (c) => (c.body.abort ? { json: { ok: true } } : { status: 409, json: { error: "this transfer is discarded here" } }));
  stubTask(l, "succeeded");
  const id = row(l, "out", "packing", { task_id: "t", passphrase: "p".repeat(30) });
  await l.flow.tickOut();
  const after = l.store.getTransfer(id, "out")!;
  assert.deepEqual([after.state, after.passphrase, after.link_id], ["failed", null, null]);
  assert.deepEqual(deleted, [`xfer-${id}`]);
});

test("starting is given up an hour after packing ended, and the other server is told", async () => {
  const l = await load();
  const deleted = reset(l, (c) => (c.body.abort ? { json: { ok: true } } : "lost"));
  stubTask(l, "succeeded", Date.now() - 2 * 3600_000);
  const id = row(l, "out", "packing", { task_id: "t", passphrase: "p".repeat(30) });
  await l.flow.tickOut();
  assert.equal(l.store.getTransfer(id, "out")?.state, "failed");
  assert.equal(deleted.length, 1);
  assert.equal(typeof calls.at(-1)?.body.abort, "string");
});

test("an agent that does not answer ends nothing, a task it does not know does", async () => {
  const l = await load();
  reset(l, () => ({ json: { ok: true } }));
  const out = row(l, "out", "packing", { task_id: "t", passphrase: "p".repeat(30) });
  const pulling = row(l, "in", "pulling", { task_id: "t" });
  const installing = row(l, "in", "installing", { task_id: "t" });
  l.db().prepare(`UPDATE transfers SET updated_at = ?`).run(Date.now() - 3600_000);
  l.agent.transfers.status = async () => ({ id: installing, arrived: true, journal: null });
  l.agent.tasks.get = async () => {
    throw new Error("connect ECONNREFUSED");
  };
  const states = () => [l.store.getTransfer(out, "out"), l.store.getTransfer(pulling, "in"), l.store.getTransfer(installing, "in")].map((r) => r?.state);
  await l.flow.tickOut();
  await l.flow.tickIn();
  assert.deepEqual(states(), ["packing", "pulling", "installing"]);
  l.agent.tasks.get = async () => {
    throw new l.AgentError(404, "{}");
  };
  await l.flow.tickOut();
  await l.flow.tickIn();
  assert.deepEqual(states(), ["failed", "failed", "failed"]);
});

test("a failed install is followed further, so a second try can finish", async () => {
  const l = await load();
  const deleted = reset(l, () => ({ json: { state: "failed", error: "a step failed" } }));
  const id = row(l, "out", "installing");
  const link = l.links.createLink(`xfer-${id}`, 24, null, "/api/transfer-pull/");
  l.store.updateTransfer(id, "out", { link_id: link.id });
  await l.flow.tickOut();
  assert.equal(l.store.getTransfer(id, "out")?.state, "failed");
  assert.equal(l.links.linkState(l.links.getLink(link.id)!), "open");
  assert.deepEqual(deleted, []);
  reply = () => ({
    json: { state: "done", error: null, results: { results: { "zone:example.com": "installed" }, notes: 7 }, addresses: { ipv4: "192.0.2.2", ns: ["ns1.example"] } },
  });
  l.store.updateTransfer(id, "out", { state: "installing" }, ["failed"]);
  await l.flow.tickOut();
  const after = l.store.getTransfer(id, "out")!;
  assert.deepEqual([after.state, after.error, after.link_id], ["done", null, null]);
  assert.equal(l.store.parseCutover(after).ipv4, "192.0.2.2");
  assert.deepEqual(l.store.parseResults(after).notes, []);
  assert.deepEqual(deleted, [`xfer-${id}`]);
});

test("a failed transfer is asked about on its own", async () => {
  const l = await load();
  reset(l, () => ({ json: { state: "installing" } }));
  const id = row(l, "out", "failed", { error: "a step failed" });
  const other = row(l, "out", "failed");
  const link = l.links.createLink(`xfer-${id}`, 24, null, "/api/transfer-pull/");
  l.store.updateTransfer(id, "out", { link_id: link.id });
  await l.flow.tickOut();
  assert.deepEqual([l.store.getTransfer(id, "out")?.state, l.store.getTransfer(other, "out")?.state], ["installing", "failed"]);
  assert.equal(calls.length, 1);
});

test("an accept without an answer stays accepted and is sent again", async () => {
  const l = await load();
  reset(l, () => "lost");
  l.agent.transfers.check = async () => ({ general: [], items: [], can_accept: true, free_bytes: null });
  const id = row(l, "in", "pending");
  await l.flow.accept(id, null, "test");
  assert.equal(l.store.getTransfer(id, "in")?.state, "accepted");
  assert.ok(l.store.getTransfer(id, "in")?.error);
  l.db().prepare(`UPDATE transfers SET updated_at = ?`).run(Date.now() - 120_000);
  reply = () => ({ status: 409, json: { error: "this transfer is packing here" } });
  await l.flow.tickIn();
  assert.deepEqual([l.store.getTransfer(id, "in")?.state, l.store.getTransfer(id, "in")?.error], ["accepted", null]);

  const refused = row(l, "in", "pending");
  reply = () => ({ status: 409, json: { error: "this transfer is expired here" } });
  await assert.rejects(l.flow.accept(refused, null, "test"));
  assert.equal(l.store.getTransfer(refused, "in")?.state, "pending");
});

test("an accept is stored as unanswered until the other server has taken it", async () => {
  const l = await load();
  let id = "";
  let during: string | null | undefined;
  reset(l, () => {
    during = l.store.getTransfer(id, "in")?.error;
    return { json: { ok: true } };
  });
  id = row(l, "in", "pending");
  l.agent.transfers.check = async () => ({ general: [], items: [], can_accept: true, free_bytes: null });
  await l.flow.accept(id, null, "test");
  assert.ok(during);
  assert.deepEqual([l.store.getTransfer(id, "in")?.state, l.store.getTransfer(id, "in")?.error], ["accepted", null]);
});

test("the same answer or start twice changes nothing the second time", async () => {
  const l = await load();
  reset(l, () => ({ json: { ok: true } }));
  let exports = 0;
  l.agent.transfers.export = async () => {
    exports++;
    await new Promise((r) => setTimeout(r, 20));
    return { task_id: "t" };
  };
  const out = row(l, "out", "waiting");
  const answer = () => l.flow.onAnswer(PEER, { network: "net", id: out, answer: "accepted" });
  await Promise.all([answer(), answer()]);
  await answer();
  assert.equal(exports, 1);
  assert.equal(l.store.getTransfer(out, "out")?.state, "packing");
  let pulls = 0;
  l.agent.transfers.pull = async () => ({ task_id: `p${++pulls}` });
  const id = row(l, "in", "accepted");
  const start = { network: "net", id, url: `${PEER_URL}/api/transfer-pull/x`, secret: "s".repeat(43), passphrase: "p".repeat(30) };
  await l.flow.onStart(PEER, start);
  await l.flow.onStart(PEER, start);
  assert.equal(pulls, 1);
  l.store.updateTransfer(id, "in", { state: "discarded" });
  await assert.rejects(l.flow.onStart(PEER, start), /this transfer is discarded here/);
});

test("an install whose result cannot be read yet is not settled", async () => {
  const l = await load();
  reset(l, () => ({ json: { ok: true } }));
  stubTask(l, "succeeded");
  const id = row(l, "in", "installing", { task_id: "t" });
  l.agent.transfers.status = async () => {
    throw new Error("timeout");
  };
  await l.flow.tickIn();
  assert.equal(l.store.getTransfer(id, "in")?.state, "installing");
  l.agent.transfers.status = async () =>
    ({ id, arrived: true, journal: { finished: true, results: { "zone:example.com": "installed" }, skipped: {}, notes: [] } }) as never;
  await l.flow.tickIn();
  assert.equal(l.store.getTransfer(id, "in")?.state, "done");
});

test("a request the agent refuses is not stored", async () => {
  const l = await load();
  reset(l, () => ({ json: { ok: true } }));
  l.agent.transfers.check = async () => {
    throw new l.AgentError(400, JSON.stringify({ error: "not a transfer" }));
  };
  const manifest = { kind: "vps-panel-transfer", id: "zzzzzzzzzzzzzzzzzz01", zones: [{ name: "example.com" }] };
  await assert.rejects(l.flow.onRequest(PEER, { network: "net", manifest }));
  await assert.rejects(l.flow.onRequest(PEER, { network: "net", manifest: { ...manifest, warnings: 5 } }), /malformed/);
  assert.equal(l.store.getTransfer(manifest.id, "in"), undefined);
});
