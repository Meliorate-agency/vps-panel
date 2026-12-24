import "server-only";
import { db } from "../db";
import { getNetwork } from "../networks/store";
import {
  manifestItems,
  type CutoverState,
  type CutoverView,
  type TransferCheck,
  type TransferManifest,
  type TransferSelection,
  type TransferProgress,
  type TransferView,
  cleanProgress,
} from "./types";
import { cleanCheck, cleanManifest, cleanResults, type CleanResults } from "./clean";

export type Direction = "in" | "out";

export type TransferRow = {
  id: string;
  direction: Direction;
  network_id: string;
  peer_key: string;
  peer_name: string;
  peer_url: string;
  selection_json: string | null;
  manifest_json: string;
  check_json: string | null;
  state: string;
  error: string | null;
  task_id: string | null;
  results_json: string | null;
  passphrase: string | null;
  link_id: string | null;
  pull_url: string | null;
  pull_secret: string | null;
  created_by: number | null;
  created_at: number;
  updated_at: number;
  expires_at: number | null;
  kind: "transfer" | "mailsync";
  parent_id: string | null;
  cutover_json: string | null;
  progress_json: string | null;
};

export type StoredResults = CleanResults;

export const ACTIVE_OUT = ["waiting", "packing", "installing"];
export const ACTIVE_IN = ["pending", "accepted", "pulling", "installing"];

export function getTransfer(id: string, direction: Direction): TransferRow | undefined {
  return db().prepare(`SELECT * FROM transfers WHERE id = ? AND direction = ?`).get(id, direction) as TransferRow | undefined;
}

export function listTransfers(direction?: Direction): TransferRow[] {
  const weekAgo = Date.now() - 7 * 24 * 3600_000;
  const rows = db()
    .prepare(`SELECT * FROM transfers WHERE kind = 'transfer' AND (updated_at > ? OR state IN ('pending','accepted','pulling','installing','waiting','packing','failed')) ORDER BY created_at DESC LIMIT 100`)
    .all(weekAgo) as TransferRow[];
  return direction ? rows.filter((r) => r.direction === direction) : rows;
}

export function syncsOf(parentId: string, direction: Direction): TransferRow[] {
  return db()
    .prepare(`SELECT * FROM transfers WHERE kind = 'mailsync' AND parent_id = ? AND direction = ? ORDER BY created_at DESC LIMIT 20`)
    .all(parentId, direction) as TransferRow[];
}

export function rowsInState(direction: Direction, states: string[]): TransferRow[] {
  const marks = states.map(() => "?").join(",");
  return db()
    .prepare(`SELECT * FROM transfers WHERE direction = ? AND state IN (${marks})`)
    .all(direction, ...states) as TransferRow[];
}

export function pendingIncomingCount(): number {
  const r = db()
    .prepare(`SELECT COUNT(*) AS n FROM transfers WHERE direction = 'in' AND state = 'pending' AND (expires_at IS NULL OR expires_at > ?)`)
    .get(Date.now()) as { n: number } | undefined;
  return r?.n ?? 0;
}

export function insertTransfer(r: {
  id: string;
  direction: Direction;
  networkId: string;
  peerKey: string;
  peerName: string;
  peerUrl: string;
  selection: TransferSelection | null;
  manifest: TransferManifest;
  check: TransferCheck | null;
  state: string;
  createdBy: number | null;
  expiresAt: number | null;
  kind?: "transfer" | "mailsync";
  parentId?: string | null;
}): boolean {
  const now = Date.now();
  const res = db()
    .prepare(
      `INSERT OR IGNORE INTO transfers
       (id, direction, network_id, peer_key, peer_name, peer_url, selection_json, manifest_json, check_json, state,
        created_by, created_at, updated_at, expires_at, kind, parent_id)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
    )
    .run(
      r.id,
      r.direction,
      r.networkId,
      r.peerKey,
      r.peerName,
      r.peerUrl,
      r.selection ? JSON.stringify(r.selection) : null,
      JSON.stringify(r.manifest),
      r.check ? JSON.stringify(r.check) : null,
      r.state,
      r.createdBy,
      now,
      now,
      r.expiresAt,
      r.kind ?? "transfer",
      r.parentId ?? null,
    );
  return res.changes === 1;
}

type Patch = Partial<
  Pick<
    TransferRow,
    | "state"
    | "error"
    | "task_id"
    | "results_json"
    | "passphrase"
    | "link_id"
    | "pull_url"
    | "pull_secret"
    | "check_json"
    | "expires_at"
    | "cutover_json"
  >
>;

export function updateTransfer(id: string, direction: Direction, patch: Patch, onlyFrom?: string[]): boolean {
  const keys = Object.keys(patch) as (keyof Patch)[];
  const sets = [...keys.map((k) => `${k} = ?`), "updated_at = ?"];
  const values: unknown[] = [...keys.map((k) => patch[k] ?? null), Date.now(), id, direction];
  let where = "id = ? AND direction = ?";
  if (onlyFrom && onlyFrom.length) {
    where += ` AND state IN (${onlyFrom.map(() => "?").join(",")})`;
    values.push(...onlyFrom);
  }
  return db().prepare(`UPDATE transfers SET ${sets.join(", ")} WHERE ${where}`).run(...values).changes === 1;
}

export function setProgress(id: string, direction: Direction, progress: TransferProgress): void {
  db().prepare(`UPDATE transfers SET progress_json = ? WHERE id = ? AND direction = ?`).run(JSON.stringify(progress), id, direction);
}

export function parseProgress(row: TransferRow): TransferProgress | null {
  try {
    return cleanProgress(JSON.parse(row.progress_json ?? ""));
  } catch {
    return null;
  }
}

const PROGRESS_STAGES: Record<Direction, Record<string, string[]>> = {
  out: { packing: ["packing"], installing: ["downloading", "installing"] },
  in: { accepted: ["packing"], pulling: ["downloading"], installing: ["installing"] },
};

function liveProgress(row: TransferRow): TransferProgress | null {
  const p = parseProgress(row);
  return p && PROGRESS_STAGES[row.direction][row.state]?.includes(p.stage) ? p : null;
}

export function parseResults(row: TransferRow): StoredResults {
  try {
    return cleanResults(JSON.parse(row.results_json ?? ""));
  } catch {
    return cleanResults(null);
  }
}

export function parseManifest(row: TransferRow): TransferManifest {
  const empty = { kind: "vps-panel-transfer", id: row.id };
  let raw: unknown = empty;
  try {
    raw = JSON.parse(row.manifest_json);
  } catch {
  }
  const m = cleanManifest(raw);
  return typeof m === "string" ? (cleanManifest(empty) as TransferManifest) : m;
}

export const EMPTY_CUTOVER: CutoverState = {
  ipv4: null,
  ipv6: null,
  ns: [],
  dns: [],
  dnsAt: null,
  dnsBackAt: null,
  removeTaskId: null,
  removeState: null,
  removedAt: null,
  autoDns: false,
  autoDnsAt: null,
  autoDnsError: null,
  autoDnsTries: 0,
  autoDnsTriedAt: null,
  nsCheckedAt: null,
  nsMoved: [],
};

export function parseCutover(row: TransferRow): CutoverState {
  try {
    const c = { ...EMPTY_CUTOVER, ...(JSON.parse(row.cutover_json ?? "{}") as Partial<CutoverState>) };
    return c.removeState === "failed" ? { ...c, removedAt: null } : c;
  } catch {
    return { ...EMPTY_CUTOVER };
  }
}

export function movedNames(m: TransferManifest, skipped: Record<string, string>): string[] {
  const names = new Set<string>();
  for (const a of m.apps) if (a.subdomain && skipped[`app:${a.name}`] === undefined) names.add(a.subdomain.toLowerCase());
  for (const s of m.sites) if (skipped[`site:${s.domain}`] === undefined) names.add(s.domain.toLowerCase());
  for (const d of m.mail) if (skipped[`mail:${d.name}`] === undefined) names.add(`mail.${d.name}`.toLowerCase());
  return [...names].sort();
}

export function arrived(r: StoredResults, kind: string, name: string): boolean {
  const key = `${kind}:${name}`;
  if (r.skipped[key] !== undefined) return false;
  return kind === "keypair" || r.results[key] !== undefined || Object.keys(r.results).length === 0;
}

function cutoverView(row: TransferRow, m: TransferManifest, r: StoredResults): CutoverView {
  const items = manifestItems(m);
  const removable = items.filter((i) => arrived(r, i.kind, i.name));
  return {
    ...parseCutover(row),
    names: movedNames(m, r.skipped),
    zonesMoved: m.zones.filter((z) => r.skipped[`zone:${z.name}`] === undefined).map((z) => z.name),
    mailDomains: m.mail.filter((d) => r.skipped[`mail:${d.name}`] === undefined).map((d) => d.name),
    syncs: syncsOf(row.id, "out").map((x) => ({
      id: x.id,
      state: x.state,
      stateText: x.state === "installing" ? "Adding the new mail on the other server" : stateText("out", x.state),
      error: x.error,
      createdAt: x.created_at,
      result: parseResults(x).notes[0] ?? null,
    })),
    removable,
    notInstalled: items.length - removable.length,
  };
}

export function parseCheck(row: TransferRow): TransferCheck | null {
  try {
    return row.check_json ? cleanCheck(JSON.parse(row.check_json)) : null;
  } catch {
    return null;
  }
}

const STATE_TEXT: Record<Direction, Record<string, string>> = {
  out: {
    waiting: "Waiting for the other server to accept",
    declined: "Declined by the other server",
    expired: "Not accepted within 24 hours",
    packing: "Packing on this server",
    installing: "Installing on the other server",
    done: "Done",
    failed: "Failed",
    cancelled: "Cancelled",
  },
  in: {
    pending: "Waiting for you to accept or decline",
    declined: "Declined",
    expired: "Expired (not accepted within 24 hours)",
    accepted: "Accepted; the other server is packing",
    pulling: "Downloading from the other server",
    installing: "Installing",
    done: "Done",
    failed: "Failed",
    discarded: "Discarded",
    cancelled: "Cancelled by the sending server",
  },
};

export function stateText(direction: Direction, state: string): string {
  return STATE_TEXT[direction][state] ?? state;
}

export function toView(row: TransferRow): TransferView {
  const m = parseManifest(row);
  const r = parseResults(row);
  return {
    id: row.id,
    direction: row.direction,
    networkId: row.network_id,
    networkName: getNetwork(row.network_id)?.name ?? "a network this server left",
    peerName: row.peer_name,
    peerUrl: row.peer_url,
    state: row.state,
    stateText: stateText(row.direction, row.state),
    error: row.error,
    createdAt: row.created_at,
    updatedAt: row.updated_at,
    expiresAt: row.expires_at,
    items: manifestItems(m),
    totalBytes: m.total_bytes ?? 0,
    check: parseCheck(row),
    results: Object.entries(r.results).map(([key, text]) => ({ key, text })),
    skipped: Object.entries(r.skipped).map(([key, text]) => ({ key, text })),
    notes: r.notes,
    taskId: row.task_id,
    warnings: m.warnings ?? [],
    cutover: row.direction === "out" && row.state === "done" ? cutoverView(row, m, r) : null,
    progress: liveProgress(row),
  };
}
