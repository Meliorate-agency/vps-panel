"use server";

import { revalidatePath } from "next/cache";
import { db } from "@/lib/db";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { randomUUID } from "node:crypto";
import {
  THEME_LIBRARY_SETTING_KEY,
  THEME_SETTING_KEY,
  getThemeLibrary,
} from "@/lib/accent";
import {
  MAX_SAVED_THEMES,
  normalizeThemeName,
  parseThemeConfig,
  serializeThemeConfig,
  serializeThemeLibrary,
  type SavedTheme,
} from "@/lib/theme";

export type ActionResult = { ok: true } | { ok: false; error: string };
export type SaveThemeResult =
  | { ok: true; id: string }
  | { ok: false; error: string };

export async function setThemeAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const raw = String(fd.get("theme") ?? "").trim();
  if (!raw) return { ok: false, error: "no theme submitted" };

  const cfg = parseThemeConfig(raw);
  const value = serializeThemeConfig(cfg);

  db()
    .prepare(
      `INSERT INTO settings (key, value) VALUES (?, ?)
       ON CONFLICT(key) DO UPDATE SET value = excluded.value`,
    )
    .run(THEME_SETTING_KEY, value);
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: THEME_SETTING_KEY,
    result: "ok",
    message: `${cfg.accent} v${cfg.vividness} t${cfg.tint} g${cfg.glow}${
      Object.keys(cfg.overrides).length
        ? ` +${Object.keys(cfg.overrides).length} pinned`
        : ""
    }`,
  });
  revalidatePath("/", "layout");
  return { ok: true };
}

function writeLibrary(list: SavedTheme[]): void {
  db()
    .prepare(
      `INSERT INTO settings (key, value) VALUES (?, ?)
       ON CONFLICT(key) DO UPDATE SET value = excluded.value`,
    )
    .run(THEME_LIBRARY_SETTING_KEY, serializeThemeLibrary(list));
}

function nameTaken(list: SavedTheme[], name: string, exceptId?: string): boolean {
  const k = name.toLowerCase();
  return list.some((t) => t.id !== exceptId && t.name.toLowerCase() === k);
}

export async function saveThemeAsAction(
  rawName: string,
  rawConfig: string,
): Promise<SaveThemeResult> {
  const s = await requireAdmin();
  const name = normalizeThemeName(String(rawName ?? ""));
  if (!name) return { ok: false, error: "give the theme a name" };

  const list = getThemeLibrary();
  if (list.length >= MAX_SAVED_THEMES) {
    return {
      ok: false,
      error: `you already have ${MAX_SAVED_THEMES} saved themes - delete one first`,
    };
  }
  if (nameTaken(list, name)) {
    return { ok: false, error: `"${name}" is already saved - pick another name` };
  }

  const id = randomUUID();
  writeLibrary([...list, { id, name, config: parseThemeConfig(String(rawConfig ?? "")) }]);
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: THEME_LIBRARY_SETTING_KEY,
    result: "ok",
    message: `saved "${name}"`,
  });
  revalidatePath("/settings");
  return { ok: true, id };
}

export async function updateSavedThemeAction(
  id: string,
  rawConfig: string,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const list = getThemeLibrary();
  const found = list.find((t) => t.id === id);
  if (!found) return { ok: false, error: "that theme no longer exists" };

  writeLibrary(
    list.map((t) =>
      t.id === id ? { ...t, config: parseThemeConfig(String(rawConfig ?? "")) } : t,
    ),
  );
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: THEME_LIBRARY_SETTING_KEY,
    result: "ok",
    message: `updated "${found.name}"`,
  });
  revalidatePath("/settings");
  return { ok: true };
}

export async function renameSavedThemeAction(
  id: string,
  rawName: string,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const name = normalizeThemeName(String(rawName ?? ""));
  if (!name) return { ok: false, error: "give the theme a name" };

  const list = getThemeLibrary();
  const found = list.find((t) => t.id === id);
  if (!found) return { ok: false, error: "that theme no longer exists" };
  if (nameTaken(list, name, id)) {
    return { ok: false, error: `"${name}" is already saved - pick another name` };
  }

  writeLibrary(list.map((t) => (t.id === id ? { ...t, name } : t)));
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: THEME_LIBRARY_SETTING_KEY,
    result: "ok",
    message: `renamed "${found.name}" to "${name}"`,
  });
  revalidatePath("/settings");
  return { ok: true };
}

export async function deleteSavedThemeAction(id: string): Promise<ActionResult> {
  const s = await requireAdmin();
  const list = getThemeLibrary();
  const found = list.find((t) => t.id === id);
  if (!found) return { ok: true };

  writeLibrary(list.filter((t) => t.id !== id));
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: THEME_LIBRARY_SETTING_KEY,
    result: "ok",
    message: `deleted "${found.name}"`,
  });
  revalidatePath("/settings");
  return { ok: true };
}
