import "server-only";
import { db } from "../db";
import { getNetwork } from "../networks/store";
import {
  manifestItems,
  type TransferCheck,
  type TransferManifest,
  type TransferSelection,
  type TransferView,
} from "./types";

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
};

export type StoredResults = {
  results: Record<string, string>;
  skipped: Record<string, string>;
  notes: string[];
};

export const ACTIVE_OUT = ["waiting", "packing", "installing"];
export const ACTIVE_IN = ["pending", "accepted", "pulling", "installing"];

export function getTransfer(id: string, direction: Direction): TransferRow | undefined {
  return db().prepare(`SELECT * FROM transfers WHERE id = ? AND direction = ?`).get(id, direction) as TransferRow | undefined;
}

export function listTransfers(direction?: Direction): TransferRow[] {
  const weekAgo = Date.now() - 7 * 24 * 3600_000;
  const rows = db()
    .prepare(`SELECT * FROM transfers WHERE updated_at > ? OR state IN ('pending','accepted','pulling','installing','waiting','packing','failed') ORDER BY created_at DESC LIMIT 100`)
    .all(weekAgo) as TransferRow[];
  return direction ? rows.filter((r) => r.direction === direction) : rows;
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
}): boolean {
  const now = Date.now();
  const res = db()
    .prepare(
      `INSERT OR IGNORE INTO transfers
       (id, direction, network_id, peer_key, peer_name, peer_url, selection_json, manifest_json, check_json, state,
        created_by, created_at, updated_at, expires_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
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
    );
  return res.changes === 1;
}

type Patch = Partial<
  Pick<
    TransferRow,
    "state" | "error" | "task_id" | "results_json" | "passphrase" | "link_id" | "pull_url" | "pull_secret" | "check_json" | "expires_at"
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

export function parseResults(row: TransferRow): StoredResults {
  try {
    const r = JSON.parse(row.results_json ?? "") as Partial<StoredResults>;
    return { results: r.results ?? {}, skipped: r.skipped ?? {}, notes: r.notes ?? [] };
  } catch {
    return { results: {}, skipped: {}, notes: [] };
  }
}

export function parseManifest(row: TransferRow): TransferManifest {
  return JSON.parse(row.manifest_json) as TransferManifest;
}

export function parseCheck(row: TransferRow): TransferCheck | null {
  try {
    return row.check_json ? (JSON.parse(row.check_json) as TransferCheck) : null;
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
  };
}
