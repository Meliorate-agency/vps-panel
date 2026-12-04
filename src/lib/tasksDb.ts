import "server-only";
import { db } from "./db";
import { getPanelTimezone, todayInTz, tzMidnightUtcMs } from "./audit";

export type TaskRow = {
  id: string;
  kind: string;
  status: string;
  started_at: string;
  finished_at: string | null;
};

const DAY_FMT_CACHE = new Map<string, Intl.DateTimeFormat>();
function dayFmt(tz: string): Intl.DateTimeFormat {
  let f = DAY_FMT_CACHE.get(tz);
  if (!f) {
    f = new Intl.DateTimeFormat("en-CA", {
      timeZone: tz,
      year: "numeric",
      month: "2-digit",
      day: "2-digit",
    });
    DAY_FMT_CACHE.set(tz, f);
  }
  return f;
}

function toTzDay(d: Date, tz: string): string {
  return dayFmt(tz).format(d);
}

function tzDayToRfc3339Range(
  day: string,
  tz: string,
): { startRfc: string; endRfc: string } {
  const nextDay = new Date(Date.parse(`${day}T00:00:00Z`) + 86_400_000).toISOString().slice(0, 10);
  return {
    startRfc: new Date(tzMidnightUtcMs(day, tz)).toISOString(),
    endRfc: new Date(tzMidnightUtcMs(nextDay, tz)).toISOString(),
  };
}

export function listTaskDays(): string[] {
  const tz = getPanelTimezone();
  const firstFrom = db().prepare(`SELECT MIN(started_at) AS ts FROM tasks WHERE started_at >= ?`);
  const lastBefore = db().prepare(`SELECT MAX(started_at) AS ts FROM tasks WHERE started_at < ?`);
  const tzDays = new Set<string>();
  let last = (db().prepare(`SELECT MAX(started_at) AS ts FROM tasks`).get() as { ts: string | null }).ts;
  while (last) {
    const utcDay = last.slice(0, 10);
    const first = (firstFrom.get(utcDay) as { ts: string }).ts;
    tzDays.add(toTzDay(new Date(first), tz));
    tzDays.add(toTzDay(new Date(last), tz));
    last = (lastBefore.get(utcDay) as { ts: string | null }).ts;
  }
  return [...tzDays].sort().reverse();
}

export function listTasksForDay(day: string, limit = 2000): TaskRow[] {
  const { startRfc, endRfc } = tzDayToRfc3339Range(day, getPanelTimezone());
  return db()
    .prepare(
      `SELECT id, kind, status, started_at, finished_at
         FROM tasks
        WHERE started_at >= ? AND started_at < ?
        ORDER BY started_at DESC
        LIMIT ?`,
    )
    .all(startRfc, endRfc, limit) as TaskRow[];
}

export function todayForTasks(): string {
  return todayInTz();
}

export function formatTaskTs(rfcTs: string | null): string {
  if (!rfcTs) return "-";
  const d = new Date(rfcTs);
  if (Number.isNaN(d.getTime())) return rfcTs;
  const fmt = new Intl.DateTimeFormat("en-GB", {
    timeZone: getPanelTimezone(),
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  });
  return fmt.format(d);
}
