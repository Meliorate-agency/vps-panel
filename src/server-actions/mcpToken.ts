"use server";

import { revalidatePath } from "next/cache";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { getTool } from "@/lib/mcp/registry";
import {
  createMcpKey,
  deleteMcpKey,
  getMcpKey,
  listMcpKeys,
  MAX_KEY_NAME,
  MAX_KEYS,
  regenerateMcpKey,
  updateMcpKey,
  type McpScope,
} from "@/lib/mcpToken";

export type GenerateResult =
  | { ok: true; token: string }
  | { ok: false; error: string };
type Result = { ok: true } | { ok: false; error: string };

function validScope(scope: unknown): scope is McpScope {
  return scope === "read" || scope === "full";
}

function cleanName(name: unknown): string | null {
  if (typeof name !== "string") return null;
  const n = name.replace(/\s+/g, " ").trim();
  if (!n || n.length > MAX_KEY_NAME) return null;
  return n;
}

function refresh() {
  revalidatePath("/settings");
  revalidatePath("/ai-agent");
}

function label(id: number, name: string): string {
  return `key=${id} name=${JSON.stringify(name)}`;
}

export async function createMcpKeyAction(name: string, scope: McpScope): Promise<GenerateResult> {
  const s = await requireAdmin();
  const n = cleanName(name);
  if (!n) return { ok: false, error: `give the key a name (up to ${MAX_KEY_NAME} characters)` };
  if (!validScope(scope)) return { ok: false, error: "unknown scope" };
  const existing = listMcpKeys();
  if (existing.length >= MAX_KEYS) return { ok: false, error: `at most ${MAX_KEYS} keys` };
  if (existing.some((k) => k.name.toLowerCase() === n.toLowerCase())) {
    return { ok: false, error: "a key with that name already exists" };
  }
  const { id, token } = createMcpKey(n, scope);
  writeAudit({ actorId: s.userId, action: "mcp.key.create", result: "ok", message: `${label(id, n)} scope=${scope}` });
  refresh();
  return { ok: true, token };
}

export async function regenerateMcpKeyAction(id: number): Promise<GenerateResult> {
  const s = await requireAdmin();
  const k = getMcpKey(Number(id));
  if (!k) return { ok: false, error: "key not found" };
  const token = regenerateMcpKey(k.id);
  if (!token) return { ok: false, error: "key not found" };
  writeAudit({ actorId: s.userId, action: "mcp.key.rotate", result: "ok", message: label(k.id, k.name) });
  refresh();
  return { ok: true, token };
}

export async function updateMcpKeyAction(
  id: number,
  patch: { name?: string; scope?: McpScope; disabledTools?: string[] },
): Promise<Result> {
  const s = await requireAdmin();
  const k = getMcpKey(Number(id));
  if (!k) return { ok: false, error: "key not found" };
  const next: { name?: string; scope?: McpScope; disabledTools?: string[] } = {};
  if (patch.name !== undefined) {
    const n = cleanName(patch.name);
    if (!n) return { ok: false, error: `give the key a name (up to ${MAX_KEY_NAME} characters)` };
    if (listMcpKeys().some((o) => o.id !== k.id && o.name.toLowerCase() === n.toLowerCase())) {
      return { ok: false, error: "a key with that name already exists" };
    }
    next.name = n;
  }
  if (patch.scope !== undefined) {
    if (!validScope(patch.scope)) return { ok: false, error: "unknown scope" };
    next.scope = patch.scope;
  }
  if (patch.disabledTools !== undefined) {
    if (!Array.isArray(patch.disabledTools)) return { ok: false, error: "bad tool list" };
    const names = Array.from(new Set(patch.disabledTools.filter((t) => typeof t === "string")));
    const unknown = names.find((t) => !getTool(t));
    if (unknown) return { ok: false, error: `unknown tool: ${unknown}` };
    next.disabledTools = names.sort();
  }
  updateMcpKey(k.id, next);
  const parts = [label(k.id, next.name ?? k.name)];
  if (next.name && next.name !== k.name) parts.push(`renamed_from=${JSON.stringify(k.name)}`);
  if (next.scope) parts.push(`scope=${next.scope}`);
  if (next.disabledTools) parts.push(`disabled=${next.disabledTools.length ? next.disabledTools.join(",") : "none"}`);
  writeAudit({ actorId: s.userId, action: "mcp.key.update", result: "ok", message: parts.join(" ") });
  refresh();
  return { ok: true };
}

export async function deleteMcpKeyAction(id: number): Promise<Result> {
  const s = await requireAdmin();
  const k = getMcpKey(Number(id));
  if (!k) return { ok: false, error: "key not found" };
  deleteMcpKey(k.id);
  writeAudit({ actorId: s.userId, action: "mcp.key.delete", result: "ok", message: label(k.id, k.name) });
  refresh();
  return { ok: true };
}
