import "server-only";
import { db } from "./db";
import { getSetting, setSetting } from "./settings";

const KEY = "mcp.commands";
const LIMIT_KEY = "mcp.commands_limit";
const NO_LIMIT = "off";

export const MAX_COMMANDS = 50;
export const MAX_COMMAND_LENGTH = 200;
export const MAX_SHELL_COMMAND_BYTES = 8000;

export const DEFAULT_COMMANDS = [
  "npm ci",
  "npm install",
  "npm run build",
  "npm run db:generate",
  "npm run db:migrate",
  "npm run migrate",
  "npx prisma generate",
  "npx prisma migrate deploy",
  "npx drizzle-kit migrate",
];

export function normalizeCommand(command: string): string {
  return command.replace(/ +/g, " ").trim();
}

export function checkCommand(command: string): string | null {
  if (!command) return "type a command, for example npm run db:migrate";
  if (command.length > MAX_COMMAND_LENGTH) return `a command can have at most ${MAX_COMMAND_LENGTH} characters`;
  if (/&&|\|\||;/.test(command)) return "add one command at a time: each step gets its own line in the list";
  if (!/^[A-Za-z0-9_@:./=,+% -]+$/.test(command)) {
    return "use only letters, digits, spaces and _ @ : . / = , + % - (commands do not go through a shell)";
  }
  const program = command.split(" ")[0];
  if (program.includes("=")) return "variables cannot be set in the command: it already gets the app's own variables";
  if (!/^(\.\/)?[A-Za-z0-9]/.test(program)) return "start with a program name, for example npm";
  return null;
}

export function listMcpCommands(): string[] {
  const raw = getSetting(KEY, "");
  if (!raw) return [...DEFAULT_COMMANDS];
  try {
    const v: unknown = JSON.parse(raw);
    if (!Array.isArray(v)) return [];
    return v.filter((c): c is string => typeof c === "string" && checkCommand(c) === null);
  } catch {
    return [];
  }
}

export function saveMcpCommands(commands: string[]): void {
  setSetting(KEY, JSON.stringify(commands));
}

export function appsRunningBeforeRestart(command: string): string[] {
  const rows = db()
    .prepare(`SELECT name FROM apps WHERE pre_restart_command = ? ORDER BY name`)
    .all(command) as { name: string }[];
  return rows.map((r) => r.name);
}

export function commandInUse(command: string): string | null {
  const apps = appsRunningBeforeRestart(command);
  if (apps.length === 0) return null;
  return `"${command}" runs before the restart of ${apps.join(", ")}: choose another command on the app's page first`;
}

export type ListChange = { ok: true; command: string; changed: boolean } | { ok: false; error: string };

export function addCommand(requested: string): ListChange {
  const command = normalizeCommand(requested);
  const problem = checkCommand(command);
  if (problem) return { ok: false, error: problem };
  const commands = listMcpCommands();
  if (commands.includes(command)) return { ok: true, command, changed: false };
  if (commands.length >= MAX_COMMANDS) return { ok: false, error: `at most ${MAX_COMMANDS} commands` };
  saveMcpCommands([...commands, command]);
  return { ok: true, command, changed: true };
}

export function removeCommand(requested: string): ListChange {
  const command = normalizeCommand(requested);
  const commands = listMcpCommands();
  if (!commands.includes(command)) return { ok: true, command, changed: false };
  const used = commandInUse(command);
  if (used) return { ok: false, error: used };
  saveMcpCommands(commands.filter((c) => c !== command));
  return { ok: true, command, changed: true };
}

export function commandsLimited(): boolean {
  return getSetting(LIMIT_KEY, "") !== NO_LIMIT;
}

export function setCommandsLimited(limited: boolean): void {
  setSetting(LIMIT_KEY, limited ? "on" : NO_LIMIT);
}

export function allowedCommand(command: string): { command: string; shell: boolean } {
  if (commandsLimited()) return { command: approvedCommand(command), shell: false };
  if (!command.trim()) throw new Error("command must not be empty");
  if (Buffer.byteLength(command, "utf8") > MAX_SHELL_COMMAND_BYTES) {
    throw new Error(`command is too long (at most ${MAX_SHELL_COMMAND_BYTES} bytes)`);
  }
  return { command, shell: true };
}

function approvedCommand(command: string): string {
  const wanted = normalizeCommand(command);
  const approved = listMcpCommands();
  if (approved.includes(wanted)) return wanted;
  throw new Error(
    approved.length === 0
      ? "no commands are approved: add one with apps.add_command if this key has it, or on the panel's MCP page, Commands tab"
      : `not an approved command. Approved: ${approved.join(" | ")}. Add one with apps.add_command if this key has it, or on the panel's MCP page, Commands tab`,
  );
}
