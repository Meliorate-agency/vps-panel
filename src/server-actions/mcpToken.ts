"use server";

import { revalidatePath } from "next/cache";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import {
  clearMcpToken,
  regenerateMcpToken,
  setMcpTokenScope,
  type McpScope,
} from "@/lib/mcpToken";

export type GenerateResult =
  | { ok: true; token: string }
  | { ok: false; error: string };
type Result = { ok: true } | { ok: false; error: string };

function validScope(scope: unknown): scope is McpScope {
  return scope === "read" || scope === "full";
}

function refresh() {
  revalidatePath("/settings");
  revalidatePath("/ai-agent");
}

export async function generateMcpTokenAction(scope: McpScope): Promise<GenerateResult> {
  const s = await requireAdmin();
  if (!validScope(scope)) return { ok: false, error: "unknown scope" };
  const token = regenerateMcpToken(scope);
  writeAudit({ actorId: s.userId, action: "mcp.token.rotate", result: "ok", message: `scope=${scope}` });
  refresh();
  return { ok: true, token };
}

export async function setMcpScopeAction(scope: McpScope): Promise<Result> {
  const s = await requireAdmin();
  if (!validScope(scope)) return { ok: false, error: "unknown scope" };
  setMcpTokenScope(scope);
  writeAudit({ actorId: s.userId, action: "mcp.token.scope", result: "ok", message: `scope=${scope}` });
  refresh();
  return { ok: true };
}

export async function clearMcpTokenAction(): Promise<Result> {
  const s = await requireAdmin();
  clearMcpToken();
  writeAudit({ actorId: s.userId, action: "mcp.token.clear", result: "ok" });
  refresh();
  return { ok: true };
}
