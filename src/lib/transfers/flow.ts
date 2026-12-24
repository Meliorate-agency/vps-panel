import "server-only";
import crypto from "node:crypto";
import { agent, AgentError, type TaskState } from "../agent";
import { writeAudit } from "../audit";
import { agentErrorMessage } from "../redirects";
import { createLink, forgetOldAddresses, getLink, linkState, revokeLink } from "../serverSnapshots/links";
import { nodeIdentity, ownName } from "../networks/identity";
import { PeerError, peerRequest } from "../networks/peer";
import { MAX_BODY, cleanName, randomToken } from "../networks/protocol";
import { getMember, getNetwork, type MemberRow, type NetworkRow } from "../networks/store";
import {
  ACTIVE_IN,
  ACTIVE_OUT,
  getTransfer,
  insertTransfer,
  parseCheck,
  parseCutover,
  parseManifest,
  parseProgress,
  parseResults,
  rowsInState,
  setProgress,
  syncsOf,
  updateTransfer,
  type StoredResults,
  type TransferRow,
} from "./store";
import {
  REQUEST_TTL_MS,
  TRANSFER_ID,
  itemKeys,
  cleanProgress,
  manifestItems,
  type ProgressStage,
  type TransferCheck,
  type TransferManifest,
  type TransferProgress,
  type TransferSelection,
} from "./types";
import { cleanCheck, cleanManifest, cleanResults } from "./clean";

const PEER_TIMEOUT_MS = 60_000;
const START_RETRY_MS = 60 * 60_000;
const GONE_MS = 10 * 60_000;
const STATUS_WAIT_MS = 60 * 60_000;
const ANSWER_RETRY_MS = 60_000;
const WATCH_EVERY_MS = 60_000;
const WATCH_MS = 7 * 24 * 3600_000;
const LINK_HOURS = 24;
const CLEAN_EVERY_MS = 6 * 3600_000;
const LINK_SECRET = /^[A-Za-z0-9_-]{43}$/;
const NO_ANSWER_YET = "the other server has not confirmed yet; it is asked again every minute";

export class TransferError extends Error {}

export function newTransferId(): string {
  const alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";
  const bytes = crypto.randomBytes(20);
  return Array.from(bytes, (b) => alphabet[b % alphabet.length]).join("");
}

export function bundleName(id: string): string {
  return `xfer-${id}`;
}

export function errText(e: unknown): string {
  if (e instanceof PeerError) return e.message;
  return agentErrorMessage(e).replace(/^(conflict|invalid input|not found): /, "");
}

export function peerOf(networkId: string, key: string): { net: NetworkRow; member: MemberRow } {
  const net = getNetwork(networkId);
  if (!net) throw new TransferError("this server is not in that network");
  const me = nodeIdentity().publicKey;
  if (key === me) throw new TransferError("a server cannot transfer to itself");
  if (!getMember(net.id, me)) throw new TransferError("this server is not a member of that network");
  const member = getMember(net.id, key);
  if (!member) throw new TransferError("that server is not a member of the network");
  return { net, member };
}

export async function call<T extends Record<string, unknown>>(member: MemberRow, path: string, body: Record<string, unknown>): Promise<T> {
  const { data } = await peerRequest<T>({ url: member.url, path, to: member.public_key, body, timeoutMs: PEER_TIMEOUT_MS });
  return data;
}

function fitsPeer(body: unknown): void {
  if (Buffer.byteLength(JSON.stringify(body)) > MAX_BODY - 2048) {
    throw new TransferError("the item list is too long for one request; transfer fewer items at a time");
  }
}

async function plan(selection: TransferSelection, id: string): Promise<TransferManifest> {
  let m: TransferManifest;
  try {
    m = await agent.transfers.plan(selection);
  } catch (e) {
    throw new TransferError(errText(e));
  }
  return { ...m, id };
}

export async function preflight(
  networkId: string,
  to: string,
  selection: TransferSelection,
): Promise<{ manifest: TransferManifest; check: TransferCheck }> {
  const { net, member } = peerOf(networkId, to);
  const manifest = await plan(selection, newTransferId());
  const body = { network: net.id, manifest };
  fitsPeer(body);
  try {
    const check = cleanCheck((await call(member, "/api/peer/transfer/preflight", body)).check);
    if (!check) throw new TransferError("the other server sent no check result");
    return { manifest, check };
  } catch (e) {
    if (e instanceof TransferError) throw e;
    throw new TransferError(`${member.live_name || member.name}: ${errText(e)}`);
  }
}

export async function send(networkId: string, to: string, selection: TransferSelection, userId: number | null, redirectDns = false): Promise<string> {
  const { net, member } = peerOf(networkId, to);
  const id = newTransferId();
  const manifest = await plan(selection, id);
  const body = { network: net.id, manifest, name: ownName() };
  fitsPeer(body);
  insertTransfer({
    id,
    direction: "out",
    networkId: net.id,
    peerKey: member.public_key,
    peerName: member.live_name || member.name,
    peerUrl: member.url,
    selection,
    manifest,
    check: null,
    state: "waiting",
    createdBy: userId,
    expiresAt: Date.now() + REQUEST_TTL_MS,
  });
  if (redirectDns && manifest.zones.length) updateTransfer(id, "out", { cutover_json: JSON.stringify({ autoDns: true }) });
  try {
    const check = cleanCheck((await call(member, "/api/peer/transfer/request", body)).check);
    if (check) updateTransfer(id, "out", { check_json: JSON.stringify(check) });
  } catch (e) {
    const msg = errText(e);
    updateTransfer(id, "out", { state: "failed", error: `the request did not reach ${member.url}: ${msg}` });
    throw new TransferError(`${member.live_name || member.name}: ${msg}`);
  }
  writeAudit({
    actorId: userId,
    action: "transfer.send",
    target: member.url,
    request: manifestItems(manifest).map((i) => `${i.kind}:${i.name}`),
    result: "ok",
    message: `transfer ${id} asked of ${member.live_name || member.name}: ${manifestItems(manifest).length} item(s)`,
  });
  return id;
}

function requireMember(networkId: unknown, key: string): { net: NetworkRow; member: MemberRow } {
  if (typeof networkId !== "string") throw new TransferError("no network named");
  return peerOf(networkId, key);
}

function readManifest(raw: unknown): TransferManifest {
  const m = cleanManifest(raw);
  if (typeof m === "string") throw new TransferError(m);
  return m;
}

function saidNo(e: unknown): boolean {
  return e instanceof PeerError && e.status >= 400 && e.status < 500 && e.status !== 408 && e.status !== 429;
}

export function stateThere(e: unknown): string | null {
  if (!(e instanceof PeerError) || e.status !== 409) return null;
  return /^this transfer is ([a-z]{1,20}) here$/.exec(e.message)?.[1] ?? null;
}

export async function onPreflight(key: string, body: Record<string, unknown>): Promise<Record<string, unknown>> {
  requireMember(body.network, key);
  const manifest = readManifest(body.manifest);
  try {
    return { check: await agent.transfers.check(manifest) };
  } catch (e) {
    throw new TransferError(errText(e));
  }
}

export async function onRequest(key: string, body: Record<string, unknown>): Promise<Record<string, unknown>> {
  const { net, member } = requireMember(body.network, key);
  const manifest = readManifest(body.manifest);
  if (manifestItems(manifest).length === 0) throw new TransferError("the request holds no items");
  const senderName = (() => {
    try {
      return cleanName(body.name, "Name");
    } catch {
      return member.live_name || member.name;
    }
  })();
  let check: TransferCheck | null = null;
  try {
    check = await agent.transfers.check(manifest);
  } catch (e) {
    if (e instanceof AgentError && (e.status === 400 || e.status === 422)) throw new TransferError(errText(e));
    check = { general: [{ kind: "general", name: "check", level: "warn", message: errText(e), new_port: null }], items: [], can_accept: false, free_bytes: null };
  }
  const stored = insertTransfer({
    id: manifest.id,
    direction: "in",
    networkId: net.id,
    peerKey: member.public_key,
    peerName: senderName,
    peerUrl: member.url,
    selection: null,
    manifest,
    check,
    state: "pending",
    createdBy: null,
    expiresAt: Date.now() + REQUEST_TTL_MS,
  });
  if (!stored) throw new TransferError("a transfer with this id is here already");
  const items = manifestItems(manifest);
  writeAudit({
    actorId: null,
    action: "transfer.request",
    target: member.url,
    request: items.map((i) => `${i.kind}:${i.name}`),
    result: "ok",
    message: `transfer ${manifest.id} from ${senderName}: ${items.length} item(s), waiting for accept`,
  });
  const lines = items.slice(0, 40).map((i) => `- ${i.kind} ${i.name}${i.detail ? ` (${i.detail})` : ""}`);
  if (items.length > 40) lines.push(`- and ${items.length - 40} more`);
  agent.notifications
    .send(
      "network.transfer_request",
      `${senderName} asks to transfer ${items.length} item(s) to ${ownName()}`,
      [
        `${senderName} (${member.url}) in the network "${net.name}" asks to copy these items to ${ownName()}:`,
        ...lines,
        "",
        "Nothing is installed until you accept it on My Networks (or with the MCP tool transfers.accept). The request expires in 24 hours.",
      ].join("\n"),
    )
    .catch((e) => console.error("[transfers] request notification not sent:", e instanceof Error ? e.message : e));
  return { ok: true, check };
}

export async function accept(id: string, actorId: number | null, via: string): Promise<void> {
  const row = getTransfer(id, "in");
  if (!row) throw new TransferError("no such incoming transfer");
  if (row.state !== "pending") throw new TransferError(`this transfer is ${row.state}, not waiting for an answer`);
  if (row.expires_at && row.expires_at <= Date.now()) {
    updateTransfer(id, "in", { state: "expired" }, ["pending"]);
    throw new TransferError("this request has expired; ask the other server to send it again");
  }
  const { member } = requireMember(row.network_id, row.peer_key);
  const manifest = parseManifest(row);
  if (manifestItems(manifest).length === 0) throw new TransferError("this request cannot be read; ask the other server to send it again");
  let check: TransferCheck;
  try {
    check = await agent.transfers.check(manifest);
  } catch (e) {
    throw new TransferError(errText(e));
  }
  updateTransfer(id, "in", { check_json: JSON.stringify(check) });
  if (!check.can_accept) {
    const why = [...check.general, ...check.items].find((c) => c.level === "block")?.message;
    throw new TransferError(`nothing of it can be installed here${why ? `: ${why}` : ""}`);
  }
  if (!updateTransfer(id, "in", { state: "accepted", error: NO_ANSWER_YET, expires_at: Date.now() + REQUEST_TTL_MS }, ["pending"])) {
    throw new TransferError("this transfer was answered already");
  }
  try {
    await call(member, "/api/peer/transfer/answer", { network: row.network_id, id, answer: "accepted" });
    updateTransfer(id, "in", { error: null }, ["accepted"]);
  } catch (e) {
    if (saidNo(e)) {
      updateTransfer(id, "in", { state: "pending", error: null, expires_at: row.expires_at }, ["accepted"]);
      throw new TransferError(`the sending server did not take the answer: ${errText(e)}`);
    }
  }
  writeAudit({
    actorId,
    action: "transfer.accept",
    target: row.peer_url,
    result: "ok",
    message: `transfer ${id} from ${row.peer_name} accepted (${via})`,
  });
}

export async function decline(id: string, actorId: number | null, via: string): Promise<void> {
  const row = getTransfer(id, "in");
  if (!row) throw new TransferError("no such incoming transfer");
  if (!updateTransfer(id, "in", { state: "declined" }, ["pending"])) {
    throw new TransferError(`this transfer is ${row.state}, not waiting for an answer`);
  }
  writeAudit({
    actorId,
    action: "transfer.decline",
    target: row.peer_url,
    result: "ok",
    message: `transfer ${id} from ${row.peer_name} declined (${via})`,
  });
  const member = getMember(row.network_id, row.peer_key);
  if (member) {
    await call(member, "/api/peer/transfer/answer", { network: row.network_id, id, answer: "declined" }).catch(() => {});
  }
}

export async function onAnswer(key: string, body: Record<string, unknown>): Promise<Record<string, unknown>> {
  requireMember(body.network, key);
  const id = typeof body.id === "string" ? body.id : "";
  const row = getTransfer(id, "out");
  if (!row || row.peer_key !== key) throw new TransferError("no such transfer");
  if (body.answer === "declined") {
    if (updateTransfer(id, "out", { state: "declined" }, ["waiting"])) {
      writeAudit({ actorId: null, action: "transfer.declined", target: row.peer_url, result: "ok", message: `transfer ${id} declined by ${row.peer_name}` });
    }
    return { ok: true };
  }
  if (body.answer !== "accepted") throw new TransferError("unknown answer");
  if (["packing", "installing", "done"].includes(row.state)) return { ok: true };
  if (row.state !== "waiting") throw new TransferError(`this transfer is ${row.state} here`);
  let started = starting.get(id);
  if (!started) {
    started = startPacking(row).finally(() => starting.delete(id));
    starting.set(id, started);
  }
  await started;
  return { ok: true };
}

const starting = new Map<string, Promise<void>>();

async function startPacking(row: TransferRow): Promise<void> {
  const { id } = row;
  const selection = JSON.parse(row.selection_json ?? "{}") as TransferSelection;
  const passphrase = randomToken(30);
  try {
    const { task_id } = await agent.transfers.export(id, passphrase, selection);
    updateTransfer(id, "out", { state: "packing", task_id, passphrase, error: null }, ["waiting"]);
  } catch (e) {
    const msg = errText(e);
    updateTransfer(id, "out", { state: "failed", error: `packing did not start: ${msg}` }, ["waiting"]);
    throw new TransferError(`the sending server could not start packing: ${msg}`);
  }
}

function acceptSync(key: string, body: Record<string, unknown>, id: string): void {
  if (!TRANSFER_ID.test(id) || getTransfer(id, "in")) return;
  const parentId = typeof body.parent === "string" ? body.parent : "";
  const parent = getTransfer(parentId, "in");
  if (!parent || parent.peer_key !== key || parent.kind !== "transfer" || parent.state !== "done") {
    throw new TransferError("a mail sync needs a finished transfer from the same server");
  }
  const domains = Array.isArray(body.domains) ? body.domains.filter((d): d is string => typeof d === "string") : [];
  const accepted = new Set(parseManifest(parent).mail.map((d) => d.name));
  const installed = parseResults(parent).skipped;
  if (!domains.length || domains.some((d) => !accepted.has(d) || installed[`mail:${d}`] !== undefined)) {
    throw new TransferError("the mail sync names a mail domain that did not come with that transfer");
  }
  const manifest = { kind: "vps-panel-transfer", id, mail: domains.map((name) => ({ name })), sync_since: 1 } as unknown as TransferManifest;
  insertTransfer({
    id,
    direction: "in",
    networkId: parent.network_id,
    peerKey: key,
    peerName: parent.peer_name,
    peerUrl: parent.peer_url,
    selection: null,
    manifest,
    check: null,
    state: "accepted",
    createdBy: null,
    expiresAt: Date.now() + REQUEST_TTL_MS,
    kind: "mailsync",
    parentId,
  });
}

export async function onStart(key: string, body: Record<string, unknown>): Promise<Record<string, unknown>> {
  requireMember(body.network, key);
  const id = typeof body.id === "string" ? body.id : "";
  if (body.kind === "mailsync" && typeof body.abort !== "string") acceptSync(key, body, id);
  const row = getTransfer(id, "in");
  if (!row || row.peer_key !== key) throw new TransferError("no such transfer");
  if (typeof body.abort === "string") {
    updateTransfer(id, "in", { state: "failed", error: `the sending server stopped: ${body.abort.slice(0, 400)}`, passphrase: null }, ["accepted", "pulling"]);
    return { ok: true };
  }
  const url = typeof body.url === "string" ? body.url : "";
  const secret = typeof body.secret === "string" ? body.secret : "";
  const passphrase = typeof body.passphrase === "string" ? body.passphrase : "";
  if (!["accepted", "pulling", "installing", "done"].includes(row.state)) throw new TransferError(`this transfer is ${row.state} here`);
  if (!url.startsWith(`${row.peer_url}/api/transfer-pull/`) || !LINK_SECRET.test(secret) || passphrase.length < 20) {
    throw new TransferError("the start message is incomplete");
  }
  if (row.state !== "accepted") {
    updateTransfer(id, "in", { pull_url: url, pull_secret: secret }, ["pulling"]);
    return { ok: true };
  }
  try {
    const { task_id } = await agent.transfers.pull(id, url, secret);
    updateTransfer(id, "in", { state: "pulling", task_id, pull_url: url, pull_secret: secret, passphrase, error: null }, ["accepted"]);
  } catch (e) {
    throw new TransferError(errText(e));
  }
  return { ok: true };
}

export async function onStatus(key: string, body: Record<string, unknown>): Promise<Record<string, unknown>> {
  requireMember(body.network, key);
  const id = typeof body.id === "string" ? body.id : "";
  const row = getTransfer(id, "in");
  if (!row || row.peer_key !== key) throw new TransferError("no such transfer");
  let addresses: Record<string, unknown> | null = null;
  if (row.state === "done" && row.kind === "transfer") {
    const ns = await agent.dns.nsPair().catch(() => null);
    if (ns) addresses = { ipv4: ns.server_ipv4, ipv6: ns.server_ipv6, ns: [ns.ns1, ns.ns2].filter(Boolean) };
  }
  const live = parseProgress(row);
  const progress = (row.state === "pulling" && live?.stage === "downloading") || (row.state === "installing" && live?.stage === "installing") ? live : null;
  return { state: row.state, error: row.error, results: row.results_json ? parseResults(row) : null, addresses, progress };
}

export function onProgress(key: string, body: Record<string, unknown>): Record<string, unknown> {
  requireMember(body.network, key);
  const id = typeof body.id === "string" ? body.id : "";
  const row = getTransfer(id, "in");
  if (!row || row.peer_key !== key) throw new TransferError("no such transfer");
  const p = cleanProgress(body.progress);
  if (row.state === "accepted" && p?.stage === "packing") setProgress(id, "in", { ...p, at: Date.now() });
  return { ok: true };
}

async function task(id: string | null): Promise<TaskState | "gone" | null> {
  if (!id) return "gone";
  return agent.tasks.get(id).catch((e) => (e instanceof AgentError && e.status === 404 ? "gone" : null));
}

function finishedAt(t: TaskState): number {
  const at = Date.parse(t.finished_at ?? "");
  return Number.isFinite(at) ? at : Date.now();
}

function lastLine(t: TaskState | null): string {
  const lines = (t?.log ?? []).filter((l) => l.trim());
  return (lines.findLast((l) => /error|stopped|not |failed/i.test(l)) ?? lines.at(-1) ?? "the task failed").slice(0, 400);
}

export function progressOf(stage: ProgressStage, t: TaskState | null): TransferProgress {
  const lines = (t?.log ?? []).map((l) => l.trim()).filter(Boolean);
  const last = lines.at(-1) ?? "";
  const m = /^progress (\d{1,3})%(?: \| (.*))?$/.exec(last);
  if (m) return { stage, percent: Math.min(100, Number(m[1])), line: (m[2] ?? "").replace(/ \| /g, " · "), at: Date.now() };
  return { stage, percent: null, line: last.replace(/^== /, "").slice(0, 200), at: Date.now() };
}

function sameProgress(a: TransferProgress | null, b: TransferProgress): boolean {
  return !!a && a.stage === b.stage && a.percent === b.percent && a.line === b.line;
}

async function pushProgress(row: TransferRow, p: TransferProgress): Promise<void> {
  const member = getMember(row.network_id, row.peer_key);
  if (!member) return;
  await peerRequest({
    url: member.url,
    path: "/api/peer/transfer/progress",
    to: member.public_key,
    body: { network: row.network_id, id: row.id, progress: p },
    timeoutMs: 8_000,
  }).catch(() => {});
}

async function dropBundle(row: TransferRow): Promise<void> {
  if (row.link_id) revokeLink(row.link_id);
  await agent.transfers.deleteBundle(bundleName(row.id)).catch(() => {});
}

async function giveUp(row: TransferRow, error: string): Promise<void> {
  updateTransfer(row.id, "out", { state: "failed", error, passphrase: null, link_id: null, pull_url: null, pull_secret: null });
  await dropBundle(row);
  const member = getMember(row.network_id, row.peer_key);
  if (member) await call(member, "/api/peer/transfer/start", { network: row.network_id, id: row.id, abort: error }).catch(() => {});
}

function startLink(row: TransferRow): { id: string; url: string; secret: string } {
  const old = row.link_id && row.pull_url && row.pull_secret ? getLink(row.link_id) : undefined;
  if (old && ["open", "in use"].includes(linkState(old))) return { id: old.id, url: row.pull_url!, secret: row.pull_secret! };
  const link = createLink(bundleName(row.id), LINK_HOURS, row.created_by, "/api/transfer-pull/");
  const [url, secret] = link.url.split("#");
  updateTransfer(row.id, "out", { link_id: link.id, pull_url: url, pull_secret: secret });
  return { id: link.id, url, secret };
}

async function sendStart(row: TransferRow, packedAt: number): Promise<void> {
  const member = getMember(row.network_id, row.peer_key);
  if (!member || !row.passphrase) {
    await giveUp(row, member ? "the passphrase of the packed files is gone; send it again" : "the other server left the network");
    return;
  }
  const link = startLink(row);
  const sent = { ...row, link_id: link.id };
  const taken = () =>
    updateTransfer(row.id, "out", { state: "installing", passphrase: null, pull_url: null, pull_secret: null, error: null }, ["packing"]);
  try {
    const extra =
      row.kind === "mailsync" ? { kind: "mailsync", parent: row.parent_id, domains: parseManifest(row).mail.map((d) => d.name) } : {};
    await call(member, "/api/peer/transfer/start", {
      network: row.network_id,
      id: row.id,
      url: link.url,
      secret: link.secret,
      passphrase: row.passphrase,
      ...extra,
    });
    taken();
  } catch (e) {
    const there = stateThere(e);
    if (there === "pulling" || there === "installing" || there === "done") {
      taken();
    } else if (there && there !== "accepted" && there !== "pending") {
      await giveUp(sent, `the other server stopped the transfer: it is ${there} there`);
    } else if (Date.now() - packedAt > START_RETRY_MS) {
      await giveUp(sent, `the other server did not take the start: ${errText(e)}`);
    } else {
      updateTransfer(row.id, "out", { error: `retrying: ${errText(e)}` });
    }
  }
}

const watched = new Map<string, number>();

function dueToWatch(row: TransferRow, now: number): boolean {
  if (now - (watched.get(row.id) ?? 0) < WATCH_EVERY_MS) return false;
  watched.set(row.id, now);
  return true;
}

async function followOther(row: TransferRow): Promise<void> {
  const member = getMember(row.network_id, row.peer_key);
  if (!member) return;
  let data: { state?: unknown; error?: unknown; results?: unknown; addresses?: Record<string, unknown> | null; progress?: unknown };
  try {
    data = await call(member, "/api/peer/transfer/status", { network: row.network_id, id: row.id });
  } catch {
    return;
  }
  const progress = cleanProgress(data.progress);
  if (progress && progress.stage !== "packing") setProgress(row.id, "out", progress);
  const patch: Parameters<typeof updateTransfer>[2] = {};
  if (data.results) {
    const results = JSON.stringify(cleanResults(data.results));
    if (results !== row.results_json) patch.results_json = results;
  }
  if (data.state === "done" || data.state === "discarded") {
    patch.state = data.state === "done" ? "done" : "failed";
    patch.error = data.state === "done" ? null : "discarded on the other server";
    patch.link_id = null;
    await dropBundle(row);
    if (data.state === "done" && data.addresses && row.kind === "transfer") {
      const a = data.addresses;
      const str = (v: unknown) => (typeof v === "string" && v.length < 64 ? v : null);
      patch.cutover_json = JSON.stringify({
        ...parseCutover(getTransfer(row.id, "out") ?? row),
        ipv4: str(a.ipv4),
        ipv6: str(a.ipv6),
        ns: Array.isArray(a.ns) ? a.ns.map(str).filter((x): x is string => !!x).slice(0, 4) : [],
      });
    }
  } else if (data.state === "failed") {
    const error = typeof data.error === "string" ? data.error.slice(0, 500) : null;
    if (row.kind === "mailsync") {
      patch.state = "failed";
      patch.link_id = null;
      await dropBundle(row);
    } else if (row.state !== "failed") {
      patch.state = "failed";
    }
    if (error !== row.error) patch.error = error;
  } else if (row.state === "failed" && (data.state === "pulling" || data.state === "installing")) {
    patch.state = "installing";
    patch.error = null;
  }
  if (Object.keys(patch).length) updateTransfer(row.id, "out", patch, ["installing", "failed"]);
}

async function followFailed(row: TransferRow, now: number): Promise<void> {
  if (now - row.updated_at > WATCH_MS) {
    updateTransfer(row.id, "out", { link_id: null }, ["failed"]);
    await dropBundle(row);
    return;
  }
  const link = getLink(row.link_id!);
  if (link && ["expired", "done"].includes(linkState(link, now))) await dropBundle(row);
  await followOther(row);
}

export async function tickOut(): Promise<void> {
  const now = Date.now();
  for (const row of rowsInState("out", ["waiting"])) {
    if (row.expires_at && row.expires_at <= now) updateTransfer(row.id, "out", { state: "expired" }, ["waiting"]);
  }
  for (const row of rowsInState("out", ["packing"])) {
    const t = await task(row.task_id);
    if (!t) continue;
    if (t === "gone") {
      if (now - row.updated_at > GONE_MS) await giveUp(row, "packing was interrupted; send it again");
      continue;
    }
    if (t.status === "pending" || t.status === "running") {
      const p = progressOf("packing", t);
      if (!sameProgress(parseProgress(row), p)) {
        setProgress(row.id, "out", p);
        await pushProgress(row, p);
      }
      continue;
    }
    if (t.status === "succeeded") await sendStart(row, finishedAt(t));
    else await giveUp(row, `packing failed: ${lastLine(t)}`);
  }
  for (const row of rowsInState("out", ["installing"])) await followOther(row);
  for (const row of rowsInState("out", ["failed"])) {
    if (row.link_id && dueToWatch(row, now)) await followFailed(row, now);
  }
}

async function startSyncImport(row: TransferRow): Promise<void> {
  const parent = row.parent_id ? getTransfer(row.parent_id, "in") : undefined;
  const allowed = new Set(parseManifest(row).mail.map((d) => d.name));
  try {
    const bundle = await agent.transfers.manifest(row.id, row.passphrase ?? "");
    const other = manifestItems(bundle).filter((i) => i.kind !== "mail" || !allowed.has(i.name));
    if (!parent || !bundle.sync_since || other.length) {
      await agent.transfers.discard(row.id).catch(() => {});
      updateTransfer(row.id, "in", { state: "failed", error: "the mail sync holds more than the mail it announced; nothing was added", passphrase: null });
      return;
    }
    const { task_id } = await agent.transfers.mailsyncImport(row.id, row.passphrase ?? "");
    updateTransfer(row.id, "in", { state: "installing", task_id, error: null });
  } catch (e) {
    updateTransfer(row.id, "in", { state: "failed", error: errText(e), passphrase: null });
  }
}

async function startImport(row: TransferRow): Promise<void> {
  if (!row.passphrase) {
    updateTransfer(row.id, "in", { state: "failed", error: "the passphrase is gone; ask the other server to send it again" });
    return;
  }
  if (row.kind === "mailsync") {
    await startSyncImport(row);
    return;
  }
  let bundle: TransferManifest;
  try {
    bundle = await agent.transfers.manifest(row.id, row.passphrase);
  } catch (e) {
    updateTransfer(row.id, "in", { state: "failed", error: `the transfer cannot be read: ${errText(e)}` });
    return;
  }
  const accepted = itemKeys(parseManifest(row));
  const extra = [...itemKeys(bundle)].filter((k) => !accepted.has(k));
  if (extra.length) {
    await agent.transfers.discard(row.id).catch(() => {});
    updateTransfer(row.id, "in", {
      state: "failed",
      error: `the transfer holds items that were not in the request you accepted (${extra.slice(0, 5).join(", ")}); nothing was installed`,
      passphrase: null,
    });
    return;
  }
  try {
    const { task_id } = await agent.transfers.import(row.id, row.passphrase);
    updateTransfer(row.id, "in", { state: "installing", task_id, error: null });
  } catch (e) {
    updateTransfer(row.id, "in", { state: "failed", error: errText(e) });
  }
}

const INTERRUPTED = "it was interrupted; try again";

async function sendAnswer(row: TransferRow): Promise<void> {
  const member = getMember(row.network_id, row.peer_key);
  if (!member) return;
  try {
    await call(member, "/api/peer/transfer/answer", { network: row.network_id, id: row.id, answer: "accepted" });
  } catch (e) {
    const there = stateThere(e);
    if (there !== "packing" && there !== "installing" && there !== "done") {
      if (saidNo(e)) updateTransfer(row.id, "in", { state: "failed", error: `the sending server did not take the answer: ${errText(e)}` }, ["accepted"]);
      return;
    }
  }
  updateTransfer(row.id, "in", { error: null }, ["accepted"]);
}

async function finishImport(row: TransferRow, t: TaskState | null): Promise<void> {
  const why = t ? lastLine(t) : INTERRUPTED;
  if (row.kind === "mailsync") {
    const ok = t?.status === "succeeded";
    const line = (t?.log ?? []).findLast((l) => l.startsWith("mail sync")) ?? why;
    updateTransfer(row.id, "in", {
      state: ok ? "done" : "failed",
      error: ok ? null : line.slice(0, 400),
      results_json: JSON.stringify({ results: {}, skipped: {}, notes: [line.slice(0, 400)] }),
      passphrase: null,
      pull_secret: null,
    });
    if (!ok) await agent.transfers.discard(row.id).catch(() => {});
    return;
  }
  const st = await agent.transfers.status(row.id).catch(() => null);
  if (!st && Date.now() - (t ? finishedAt(t) : row.updated_at) < STATUS_WAIT_MS) return;
  const j = st?.journal;
  const results: StoredResults = { results: j?.results ?? {}, skipped: j?.skipped ?? {}, notes: j?.notes ?? [] };
  const ok = (!t || t.status === "succeeded") && !!j?.finished;
  updateTransfer(row.id, "in", {
    state: ok ? "done" : "failed",
    error: ok ? null : why,
    results_json: JSON.stringify(results),
    passphrase: ok ? null : row.passphrase,
    pull_secret: ok ? null : row.pull_secret,
  });
  writeAudit({
    actorId: null,
    action: "transfer.receive",
    target: row.peer_url,
    request: Object.keys(results.results),
    result: ok ? "ok" : "error",
    message: `transfer ${row.id} from ${row.peer_name}: ${ok ? "installed" : `stopped: ${why}`}; ${Object.keys(results.results).length} installed, ${Object.keys(results.skipped).length} not installed`,
  });
}

const answered = new Map<string, number>();

export async function tickIn(): Promise<void> {
  const now = Date.now();
  for (const row of rowsInState("in", ["pending", "accepted"])) {
    if (row.expires_at && row.expires_at <= now) {
      updateTransfer(row.id, "in", { state: row.state === "pending" ? "expired" : "failed", error: row.state === "accepted" ? "the sending server did not start within 24 hours" : null }, [row.state]);
    }
  }
  for (const row of rowsInState("in", ["accepted"])) {
    if (!row.error || now - (answered.get(row.id) ?? row.updated_at) < ANSWER_RETRY_MS) continue;
    answered.set(row.id, now);
    await sendAnswer(row);
  }
  for (const row of rowsInState("in", ["pulling"])) {
    const t = await task(row.task_id);
    if (t === "gone") {
      if (now - row.updated_at > GONE_MS) updateTransfer(row.id, "in", { state: "failed", error: `the download was not finished: ${INTERRUPTED}` });
      continue;
    }
    if (t && (t.status === "pending" || t.status === "running")) setProgress(row.id, "in", progressOf("downloading", t));
    if (!t || t.status === "pending" || t.status === "running") continue;
    if (t.status === "succeeded") await startImport(row);
    else updateTransfer(row.id, "in", { state: "failed", error: `download failed: ${lastLine(t)}` });
  }
  for (const row of rowsInState("in", ["installing"])) {
    const t = await task(row.task_id);
    if (t === "gone") {
      if (now - row.updated_at > GONE_MS) await finishImport(row, null);
      continue;
    }
    if (t && (t.status === "pending" || t.status === "running")) setProgress(row.id, "in", progressOf("installing", t));
    if (!t || t.status === "pending" || t.status === "running") continue;
    await finishImport(row, t);
  }
}

export async function retryIncoming(id: string, actorId: number | null): Promise<void> {
  const row = getTransfer(id, "in");
  if (!row || row.kind !== "transfer" || row.state !== "failed") throw new TransferError("only a failed transfer can be tried again");
  const st = await agent.transfers.status(id).catch((e) => {
    throw new TransferError(errText(e));
  });
  if (st?.journal && !st.journal.finished && !st.journal.discarded && st.arrived) {
    if (!row.passphrase) throw new TransferError("the passphrase is gone; discard it and ask the other server to send it again");
    const { task_id } = await agent.transfers.import(id, row.passphrase).catch((e) => {
      throw new TransferError(errText(e));
    });
    updateTransfer(id, "in", { state: "installing", task_id, error: null });
  } else if (st?.arrived && row.passphrase) {
    await startImport({ ...row, state: "pulling" });
  } else if (row.pull_url && row.pull_secret) {
    const { task_id } = await agent.transfers.pull(id, row.pull_url, row.pull_secret).catch((e) => {
      throw new TransferError(errText(e));
    });
    updateTransfer(id, "in", { state: "pulling", task_id, error: null });
  } else {
    throw new TransferError("there is nothing to resume; ask the other server to send it again");
  }
  writeAudit({ actorId, action: "transfer.retry", target: row.peer_url, result: "ok", message: `transfer ${id}` });
}

export async function discardIncoming(id: string, actorId: number | null): Promise<void> {
  const row = getTransfer(id, "in");
  if (!row || !["failed", "accepted"].includes(row.state)) throw new TransferError("only a failed or waiting transfer can be discarded");
  try {
    await agent.transfers.discard(id);
  } catch (e) {
    throw new TransferError(errText(e));
  }
  updateTransfer(id, "in", { state: "discarded", passphrase: null, pull_secret: null, pull_url: null });
  const member = row.state === "accepted" ? getMember(row.network_id, row.peer_key) : undefined;
  if (member) await call(member, "/api/peer/transfer/answer", { network: row.network_id, id, answer: "declined" }).catch(() => {});
  writeAudit({ actorId, action: "transfer.discard", target: row.peer_url, result: "ok", message: `transfer ${id}: what it installed was removed` });
}

export function incomingForMcp(): Record<string, unknown>[] {
  return rowsInState("in", ACTIVE_IN).filter((row) => row.kind === "transfer").map((row) => {
    const check = parseCheck(row);
    const m = parseManifest(row);
    return {
      id: row.id,
      state: row.state,
      from: { name: row.peer_name, url: row.peer_url, network: getNetwork(row.network_id)?.name ?? null },
      requested_at: new Date(row.created_at).toISOString(),
      expires_at: row.expires_at ? new Date(row.expires_at).toISOString() : null,
      total_bytes: m.total_bytes ?? 0,
      items: manifestItems(m).map((i) => ({ kind: i.kind, name: i.name, detail: i.detail, bytes: i.bytes })),
      check: check
        ? {
            can_accept: check.can_accept,
            general: check.general.map((c) => ({ level: c.level, message: c.message })),
            items: check.items.map((c) => ({ kind: c.kind, name: c.name, level: c.level, message: c.message, new_port: c.new_port })),
          }
        : null,
      warnings: m.warnings ?? [],
      error: row.error,
    };
  });
}

export function startTransfers(): void {
  const g = globalThis as { __vpsTransfers?: ReturnType<typeof setInterval> };
  if (g.__vpsTransfers) return;
  let busy = false;
  let cleaned = 0;
  g.__vpsTransfers = setInterval(() => {
    if (Date.now() - cleaned > CLEAN_EVERY_MS) {
      cleaned = Date.now();
      try {
        forgetOldAddresses();
      } catch (e) {
        console.error("[transfers] old link addresses were not cleared:", e);
      }
    }
    if (busy) return;
    busy = true;
    Promise.allSettled([tickOut(), tickIn(), import("./cutover").then((c) => c.tickCutover())])
      .then((r) => r.forEach((x) => x.status === "rejected" && console.error("[transfers] tick:", x.reason)))
      .finally(() => {
        busy = false;
      });
  }, 5_000);
  g.__vpsTransfers.unref();
}

export async function syncMail(parentId: string, actorId: number | null): Promise<string> {
  const parent = getTransfer(parentId, "out");
  if (!parent || parent.kind !== "transfer" || parent.state !== "done") throw new TransferError("only a finished transfer can sync mail");
  const skipped = parseResults(parent).skipped;
  const domains = parseManifest(parent)
    .mail.map((d) => d.name)
    .filter((d) => skipped[`mail:${d}`] === undefined);
  if (!domains.length) throw new TransferError("no mail domain came with this transfer");
  if (parseCutover(parent).removedAt) throw new TransferError("the items were removed from this server already");
  const earlier = syncsOf(parentId, "out");
  if (earlier.some((x) => ACTIVE_OUT.includes(x.state))) throw new TransferError("a mail sync is running already");
  const from = earlier.find((x) => x.state === "done")?.created_at ?? parent.created_at;
  const since = Math.floor(from / 1000) - 600;
  const member = getMember(parent.network_id, parent.peer_key);
  if (!member) throw new TransferError("the other server is no longer in the network");
  const id = newTransferId();
  const passphrase = randomToken(30);
  let taskId: string;
  try {
    taskId = (await agent.transfers.mailsyncExport(id, passphrase, domains, since)).task_id;
  } catch (e) {
    throw new TransferError(errText(e));
  }
  const manifest = { kind: "vps-panel-transfer", id, mail: domains.map((name) => ({ name })), sync_since: since } as unknown as TransferManifest;
  insertTransfer({
    id,
    direction: "out",
    networkId: parent.network_id,
    peerKey: parent.peer_key,
    peerName: parent.peer_name,
    peerUrl: parent.peer_url,
    selection: null,
    manifest,
    check: null,
    state: "packing",
    createdBy: actorId,
    expiresAt: null,
    kind: "mailsync",
    parentId,
  });
  updateTransfer(id, "out", { task_id: taskId, passphrase });
  writeAudit({ actorId, action: "transfer.mail_sync", target: parent.peer_url, result: "ok", message: `transfer ${parentId}: mail of ${domains.join(", ")} again` });
  return id;
}
