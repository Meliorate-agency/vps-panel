import "server-only";
import { agent, type BackupEvery, type BackupScheduleChange } from "@/lib/agent";
import { WEEKDAYS } from "@/lib/backups";
import { optionalBoolean, optionalString, type Tool } from "../types";

const EVERY: BackupEvery[] = ["6h", "12h", "day", "week"];
const DAYS = WEEKDAYS.map((d) => d.toLowerCase());

export function scheduleChange(args: Record<string, unknown>): BackupScheduleChange {
  const change: BackupScheduleChange = {};
  const enabled = optionalBoolean(args, "enabled");
  const every = optionalString(args, "every");
  const time = optionalString(args, "time");
  const weekday = optionalString(args, "weekday");
  if (enabled !== undefined) change.enabled = enabled;
  if (every !== undefined) {
    const known = EVERY.find((e) => e === every);
    if (!known) throw new Error(`every must be one of ${EVERY.join(", ")}`);
    change.every = known;
  }
  if (time !== undefined) change.time = time;
  if (weekday !== undefined) {
    const day = DAYS.indexOf(weekday.toLowerCase());
    if (day < 0) throw new Error(`weekday must be one of ${DAYS.join(", ")}`);
    change.weekday = day;
  }
  return change;
}

async function status() {
  const { offsite, keep, weekday, ...rest } = await agent.backups.status();
  return {
    ...rest,
    weekday: DAYS[weekday],
    keep: keep || null,
    offsite: {
      enabled: offsite.enabled,
      copying: offsite.copying,
      waiting: offsite.waiting,
      copied_at: offsite.copied_at,
      backup_at: offsite.backup_at,
      error: offsite.error,
      retry_at: offsite.retry_at,
    },
  };
}

export const TOOLS: Tool[] = [
  {
    page: "Backups",
    name: "backups.list",
    description: "List restic snapshots with id, timestamp, included paths, hostname and incomplete (true when a database could not be copied into it). An empty list means no backup was ever made; a repository that cannot be read is an error, not an empty list.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.backups.list(),
  },
  {
    page: "Backups",
    name: "backups.run",
    description:
      "Trigger the standard full restic backup (the panel's default path set). Returns a task_id; stream the log via tasks.get. When a database dump fails the task fails and no older backup is thinned out.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.backups.run(),
  },
  {
    page: "Backups",
    name: "backups.status",
    description:
      "Automatic backups and the last result. enabled: automatic backups are on. every (6h, 12h, day or week), time (HH:MM in time_zone) and, for week, weekday say when they run; keep is how many newest backups stay, or null for 7 daily, 4 weekly and 6 monthly. next_at is the next run. last is the newest run, automatic or by hand: task_id, started_at, finished_at (null while it runs), outcome (ok, partial or failed), message, total_bytes and added_bytes. last_complete_at is the last backup with every database. offsite says whether backups are also copied outside the server: enabled, copying, waiting, copied_at, backup_at (which backup), error and retry_at.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: status,
  },
  {
    page: "Backups",
    name: "backups.set_schedule",
    description:
      "Turn automatic backups on or off, or change when they run; only the arguments given are changed. They are off unless someone turned them on. How many backups are kept, the copy outside the server and the backup password are changed by a person in the panel only. Returns the same as backups.status.",
    inputSchema: {
      type: "object",
      properties: {
        enabled: { type: "boolean", description: "Make backups automatically." },
        every: { type: "string", enum: EVERY, description: "How often." },
        time: { type: "string", description: "Time of day as HH:MM in the server's time zone. With 6h or 12h it is one of the times." },
        weekday: { type: "string", enum: DAYS, description: "Day of the week, used when every is week." },
      },
      additionalProperties: false,
    },
    call: async (args) => {
      const change = scheduleChange(args);
      if (Object.keys(change).length === 0) throw new Error("give at least one of enabled, every, time and weekday");
      await agent.backups.saveSchedule(change);
      return status();
    },
  },
];
