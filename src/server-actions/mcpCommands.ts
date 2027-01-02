"use server";

import { revalidatePath } from "next/cache";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import {
  addCommand,
  checkCommand,
  commandInUse,
  DEFAULT_COMMANDS,
  listMcpCommands,
  normalizeCommand,
  removeCommand,
  saveMcpCommands,
  setCommandsLimited,
} from "@/lib/mcpCommands";

type Result = { ok: true } | { ok: false; error: string };

function changed(actorId: number, message: string): Result {
  writeAudit({ actorId, action: "mcp.commands.update", result: "ok", message });
  revalidatePath("/ai-agent");
  return { ok: true };
}

export async function setCommandsLimitedAction(limited: boolean): Promise<Result> {
  const s = await requireAdmin();
  if (typeof limited !== "boolean") return { ok: false, error: "choose Limited or No limit" };
  setCommandsLimited(limited);
  writeAudit({ actorId: s.userId, action: "mcp.commands.limit", result: "ok", message: limited ? "limited" : "no limit" });
  revalidatePath("/ai-agent");
  return { ok: true };
}

export async function addMcpCommandAction(command: string): Promise<Result> {
  const s = await requireAdmin();
  const r = addCommand(String(command ?? ""));
  if (!r.ok) return r;
  if (!r.changed) return { ok: false, error: "that command is already on the list" };
  return changed(s.userId, `added ${JSON.stringify(r.command)}`);
}

export async function editMcpCommandAction(from: string, to: string): Promise<Result> {
  const s = await requireAdmin();
  const c = normalizeCommand(String(to ?? ""));
  const problem = checkCommand(c);
  if (problem) return { ok: false, error: problem };
  const commands = listMcpCommands();
  const at = commands.indexOf(from);
  if (at < 0) return { ok: false, error: "that command is no longer on the list, reload the page" };
  if (c === from) return { ok: true };
  if (commands.includes(c)) return { ok: false, error: "that command is already on the list" };
  const used = commandInUse(from);
  if (used) return { ok: false, error: used };
  commands[at] = c;
  saveMcpCommands(commands);
  return changed(s.userId, `changed ${JSON.stringify(from)} to ${JSON.stringify(c)}`);
}

export async function removeMcpCommandAction(command: string): Promise<Result> {
  const s = await requireAdmin();
  const r = removeCommand(String(command ?? ""));
  if (!r.ok) return r;
  if (!r.changed) return { ok: true };
  return changed(s.userId, `removed ${JSON.stringify(r.command)}`);
}

export async function resetMcpCommandsAction(): Promise<Result> {
  const s = await requireAdmin();
  for (const c of listMcpCommands()) {
    const used = DEFAULT_COMMANDS.includes(c) ? null : commandInUse(c);
    if (used) return { ok: false, error: used };
  }
  saveMcpCommands([...DEFAULT_COMMANDS]);
  return changed(s.userId, "reset to the default list");
}
