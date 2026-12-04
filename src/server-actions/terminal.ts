"use server";

import { agent, type FileEntry } from "@/lib/agent";
import { requireAdmin } from "@/lib/auth";
import {
  clearHistoryForPath,
  deleteHistoryEntry,
  historyForPath,
  normalizePath,
  recentPaths,
  recordCommand,
  type HistoryRow,
} from "@/lib/terminalHistory";

export type TreeResult =
  | { ok: true; path: string; dirs: string[] }
  | { ok: false; error: string };

function toRel(absolute: string): string {
  return normalizePath(absolute).replace(/^\/+/, "");
}

export async function listDirsAction(absolute: string): Promise<TreeResult> {
  await requireAdmin();
  const path = normalizePath(absolute);
  try {
    const listing = await agent.files.list("fs", toRel(path));
    const dirs = listing.entries
      .filter((e: FileEntry) => e.kind === "dir" || (e.kind === "symlink" && e.link_is_dir))
      .map((e: FileEntry) => e.name);
    return { ok: true, path, dirs };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function historyAction(path: string): Promise<HistoryRow[]> {
  const s = await requireAdmin();
  return historyForPath(s.userId, path);
}

export async function recordCommandAction(
  path: string,
  command: string,
): Promise<HistoryRow[]> {
  const s = await requireAdmin();
  recordCommand(s.userId, path, command);
  return historyForPath(s.userId, path);
}

export async function deleteHistoryAction(id: number, path: string): Promise<HistoryRow[]> {
  const s = await requireAdmin();
  deleteHistoryEntry(s.userId, id);
  return historyForPath(s.userId, path);
}

export async function clearHistoryAction(path: string): Promise<HistoryRow[]> {
  const s = await requireAdmin();
  clearHistoryForPath(s.userId, path);
  return historyForPath(s.userId, path);
}

export async function recentPathsAction(): Promise<{ path: string; last_used_at: string }[]> {
  const s = await requireAdmin();
  return recentPaths(s.userId);
}
