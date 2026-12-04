import "server-only";
import { db } from "./db";

export type HistoryRow = {
  id: number;
  command: string;
  uses: number;
  last_used_at: string;
};

const PER_PATH_LIMIT = 100;

const MAX_COMMAND_LENGTH = 4000;

export function normalizePath(p: string): string {
  const trimmed = p.trim();
  if (!trimmed) return "/";
  const stripped = trimmed.replace(/\/+$/, "");
  return stripped === "" ? "/" : stripped;
}

export function recordCommand(actorId: number, path: string, command: string): void {
  const cmd = command.trim();
  if (!cmd || cmd.length > MAX_COMMAND_LENGTH) return;
  const dir = normalizePath(path);

  db()
    .prepare(
      `INSERT INTO terminal_history (actor_id, path, command)
       VALUES (?, ?, ?)
       ON CONFLICT (actor_id, path, command)
       DO UPDATE SET last_used_at = datetime('now'), uses = uses + 1`,
    )
    .run(actorId, dir, cmd);

  db()
    .prepare(
      `DELETE FROM terminal_history
        WHERE actor_id = ? AND path = ? AND id NOT IN (
          SELECT id FROM terminal_history
           WHERE actor_id = ? AND path = ?
           ORDER BY last_used_at DESC
           LIMIT ?
        )`,
    )
    .run(actorId, dir, actorId, dir, PER_PATH_LIMIT);
}

export function historyForPath(actorId: number, path: string, limit = 50): HistoryRow[] {
  return db()
    .prepare(
      `SELECT id, command, uses, last_used_at
         FROM terminal_history
        WHERE actor_id = ? AND path = ?
        ORDER BY last_used_at DESC
        LIMIT ?`,
    )
    .all(actorId, normalizePath(path), limit) as HistoryRow[];
}

export function deleteHistoryEntry(actorId: number, id: number): void {
  db()
    .prepare(`DELETE FROM terminal_history WHERE id = ? AND actor_id = ?`)
    .run(id, actorId);
}

export function clearHistoryForPath(actorId: number, path: string): void {
  db()
    .prepare(`DELETE FROM terminal_history WHERE actor_id = ? AND path = ?`)
    .run(actorId, normalizePath(path));
}

export function recentPaths(actorId: number, limit = 12): { path: string; last_used_at: string }[] {
  return db()
    .prepare(
      `SELECT path, MAX(last_used_at) AS last_used_at
         FROM terminal_history
        WHERE actor_id = ?
        GROUP BY path
        ORDER BY last_used_at DESC
        LIMIT ?`,
    )
    .all(actorId, limit) as { path: string; last_used_at: string }[];
}
