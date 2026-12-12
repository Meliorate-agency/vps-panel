import "server-only";
import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
import { config } from "./config";
import { db } from "./db";
import { getSetting, setSetting } from "./settings";

export type McpScope = "read" | "full";

const HASH_KEY = "mcp.token_hash";
const SCOPE_KEY = "mcp.token_scope";
const HINT_KEY = "mcp.token_hint";
const CREATED_KEY = "mcp.token_created";
const LEGACY_KEY = "mcp.token";

export const MAX_KEY_NAME = 60;
export const MAX_KEYS = 50;

export type McpKey = {
  id: number;
  name: string;
  scope: McpScope;
  hint: string;
  disabledTools: string[];
  createdAt: string | null;
  lastUsedAt: string | null;
};

export type McpTokenInfo = {
  source: "db" | "env";
  scope: McpScope;
  keys: number;
};

export type McpCaller = {
  keyId: number | null;
  name: string;
  scope: McpScope;
  disabledTools: Set<string>;
};

type Row = {
  id: number;
  name: string;
  token_hash: string;
  hint: string;
  scope: string;
  disabled_tools: string;
  created_at: string | null;
  last_used_at: string | null;
};

function sha256(s: string): Buffer {
  return createHash("sha256").update(s).digest();
}

function parseDisabled(raw: string): string[] {
  try {
    const v = JSON.parse(raw);
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

function toKey(r: Row): McpKey {
  return {
    id: r.id,
    name: r.name,
    scope: r.scope === "read" ? "read" : "full",
    hint: r.hint,
    disabledTools: parseDisabled(r.disabled_tools),
    createdAt: r.created_at,
    lastUsedAt: r.last_used_at,
  };
}

function insertKey(name: string, hashHex: string, hint: string, scope: McpScope, createdAt: string | null): number {
  const r = db()
    .prepare(
      `INSERT INTO mcp_keys (name, token_hash, hint, scope, disabled_tools, created_at)
       VALUES (?, ?, ?, ?, '[]', ?)`,
    )
    .run(name, hashHex, hint, scope, createdAt);
  return Number(r.lastInsertRowid);
}

function migrateSingleToken(): void {
  const legacy = getSetting(LEGACY_KEY, "");
  const hash = getSetting(HASH_KEY, "");
  if (!legacy && !hash) return;
  db().transaction(() => {
    if (legacy) {
      insertKey("Default key", sha256(legacy).toString("hex"), legacy.slice(-4), "full", null);
    } else {
      insertKey(
        "Default key",
        hash,
        getSetting(HINT_KEY, ""),
        getSetting(SCOPE_KEY, "full") === "read" ? "read" : "full",
        getSetting(CREATED_KEY, "") || null,
      );
    }
    for (const k of [LEGACY_KEY, HASH_KEY, HINT_KEY, CREATED_KEY, SCOPE_KEY]) setSetting(k, "");
  })();
}

export function listMcpKeys(): McpKey[] {
  migrateSingleToken();
  const rows = db().prepare(`SELECT * FROM mcp_keys ORDER BY id`).all() as Row[];
  return rows.map(toKey);
}

export function getMcpTokenInfo(): McpTokenInfo | null {
  const keys = listMcpKeys();
  if (keys.length > 0) {
    return { source: "db", scope: keys.some((k) => k.scope === "full") ? "full" : "read", keys: keys.length };
  }
  if (config.mcpToken) return { source: "env", scope: "full", keys: 0 };
  return null;
}

export function verifyMcpToken(presented: string): McpCaller | null {
  const keys = listMcpKeys();
  const got = sha256(presented);
  if (keys.length > 0) {
    const row = db()
      .prepare(`SELECT * FROM mcp_keys WHERE token_hash = ?`)
      .get(got.toString("hex")) as Row | undefined;
    if (!row) return null;
    const expected = Buffer.from(row.token_hash, "hex");
    if (expected.length !== got.length || !timingSafeEqual(expected, got)) return null;
    db().prepare(`UPDATE mcp_keys SET last_used_at = ? WHERE id = ?`).run(new Date().toISOString(), row.id);
    const k = toKey(row);
    return { keyId: k.id, name: k.name, scope: k.scope, disabledTools: new Set(k.disabledTools) };
  }
  if (!config.mcpToken) return null;
  const expected = sha256(config.mcpToken);
  if (!timingSafeEqual(expected, got)) return null;
  return { keyId: null, name: "MCP_TOKEN (.env)", scope: "full", disabledTools: new Set() };
}

export function toolAllowed(caller: McpCaller, tool: { name: string; readOnly?: boolean }): boolean {
  if (caller.scope === "read" && !tool.readOnly) return false;
  return !caller.disabledTools.has(tool.name);
}

export function createMcpKey(name: string, scope: McpScope): { id: number; token: string } {
  migrateSingleToken();
  const t = randomBytes(32).toString("hex");
  const id = insertKey(name, sha256(t).toString("hex"), t.slice(-4), scope, new Date().toISOString());
  return { id, token: t };
}

export function regenerateMcpKey(id: number): string | null {
  const t = randomBytes(32).toString("hex");
  const r = db()
    .prepare(`UPDATE mcp_keys SET token_hash = ?, hint = ?, created_at = ?, last_used_at = NULL WHERE id = ?`)
    .run(sha256(t).toString("hex"), t.slice(-4), new Date().toISOString(), id);
  return r.changes > 0 ? t : null;
}

export function getMcpKey(id: number): McpKey | null {
  const row = db().prepare(`SELECT * FROM mcp_keys WHERE id = ?`).get(id) as Row | undefined;
  return row ? toKey(row) : null;
}

export function updateMcpKey(
  id: number,
  patch: { name?: string; scope?: McpScope; disabledTools?: string[] },
): boolean {
  const k = getMcpKey(id);
  if (!k) return false;
  db()
    .prepare(`UPDATE mcp_keys SET name = ?, scope = ?, disabled_tools = ? WHERE id = ?`)
    .run(
      patch.name ?? k.name,
      patch.scope ?? k.scope,
      JSON.stringify(patch.disabledTools ?? k.disabledTools),
      id,
    );
  return true;
}

export function deleteMcpKey(id: number): boolean {
  return db().prepare(`DELETE FROM mcp_keys WHERE id = ?`).run(id).changes > 0;
}
