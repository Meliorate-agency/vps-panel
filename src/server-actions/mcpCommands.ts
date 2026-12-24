"use server";

import { revalidatePath } from "next/cache";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import {
  appsRunningBeforeRestart,
  checkCommand,
  DEFAULT_COMMANDS,
  listMcpCommands,
  MAX_COMMANDS,
  normalizeCommand,
  saveMcpCommands,
  setCommandsLimited,
} from "@/lib/mcpCommands";

type Result = { ok: true } | { ok: false; error: string };

function save(actorId: number, commands: string[], message: string): Result {
  saveMcpCommands(commands);
  writeAudit({ actorId, action: "mcp.commands.update", result: "ok", message });
  revalidatePath("/ai-agent");
  return { ok: true };
}

function inUse(commands: string[]): string | null {
  for (const c of commands) {
    const apps = appsRunningBeforeRestart(c);
    if (apps.length > 0) {
      return `"${c}" runs before the restart of ${apps.join(", ")}: choose another command on the app's page first`;
    }
  }
  return null;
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
  const c = normalizeCommand(String(command ?? ""));
  const problem = checkCommand(c);
  if (problem) return { ok: false, error: problem };
  const commands = listMcpCommands();
  if (commands.includes(c)) return { ok: false, error: "that command is already on the list" };
  if (commands.length >= MAX_COMMANDS) return { ok: false, error: `at most ${MAX_COMMANDS} commands` };
  return save(s.userId, [...commands, c], `added ${JSON.stringify(c)}`);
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
  const used = inUse([from]);
  if (used) return { ok: false, error: used };
  commands[at] = c;
  return save(s.userId, commands, `changed ${JSON.stringify(from)} to ${JSON.stringify(c)}`);
}

export async function removeMcpCommandAction(command: string): Promise<Result> {
  const s = await requireAdmin();
  const commands = listMcpCommands();
  if (!commands.includes(command)) return { ok: true };
  const used = inUse([command]);
  if (used) return { ok: false, error: used };
  return save(
    s.userId,
    commands.filter((c) => c !== command),
    `removed ${JSON.stringify(command)}`,
  );
}

export async function resetMcpCommandsAction(): Promise<Result> {
  const s = await requireAdmin();
  const used = inUse(listMcpCommands().filter((c) => !DEFAULT_COMMANDS.includes(c)));
  if (used) return { ok: false, error: used };
  return save(s.userId, [...DEFAULT_COMMANDS], "reset to the default list");
}
