import "server-only";
import { db } from "./db";
import { getSetting } from "./settings";
import { createHash } from "node:crypto";

export function writeAudit(args: {
  actorId: number | null;
  action: string;
  target?: string | null;
  request?: unknown;
  result: "ok" | "error";
  message?: string;
}) {
  const requestHash =
    args.request === undefined
      ? null
      : createHash("sha256")
          .update(JSON.stringify(args.request))
          .digest("hex")
          .slice(0, 32);
  db()
    .prepare(
      `INSERT INTO audit_log (actor_id, action, target, request_hash, result, message)
       VALUES (?, ?, ?, ?, ?, ?)`,
    )
    .run(
      args.actorId,
      args.action,
      args.target ?? null,
      requestHash,
      args.result,
      args.message ?? null,
    );
}

export type AuditRow = {
  id: number;
  ts: string;
  actor_id: number | null;
  actor_email: string | null;
  action: string;
  target: string | null;
  request_hash: string | null;
  result: string;
  message: string | null;
};

const AUDIT_SELECT = `
  SELECT a.id, a.ts, a.actor_id, u.email AS actor_email,
         a.action, a.target, a.request_hash, a.result, a.message
    FROM audit_log a
    LEFT JOIN users u ON u.id = a.actor_id
`;

export function listAudit(limit = 200): AuditRow[] {
  return db()
    .prepare(`${AUDIT_SELECT} ORDER BY a.id DESC LIMIT ?`)
    .all(limit) as AuditRow[];
}

export function getPanelTimezone(): string {
  const tz = getSetting("panel.timezone", "UTC");
  try {
    new Intl.DateTimeFormat("en", { timeZone: tz });
    return tz;
  } catch {
    return "UTC";
  }
}

function dayFmt(tz: string): Intl.DateTimeFormat {
  return new Intl.DateTimeFormat("en-CA", {
    timeZone: tz,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  });
}

function offsetFmt(tz: string): Intl.DateTimeFormat {
  return new Intl.DateTimeFormat("en-US", {
    timeZone: tz,
    timeZoneName: "shortOffset",
  });
}

function parseUtcTimestamp(ts: string): Date {
  return new Date(ts.replace(" ", "T") + "Z");
}

function toTzDay(d: Date, tz: string): string {
  return dayFmt(tz).format(d);
}

export function todayInTz(): string {
  return toTzDay(new Date(), getPanelTimezone());
}

function tzOffsetMinutes(at: Date, tz: string): number {
  const parts = offsetFmt(tz).formatToParts(at);
  const label = parts.find((p) => p.type === "timeZoneName")?.value ?? "GMT+0";
  if (label === "GMT" || label === "UTC") return 0;
  const m = label.match(/GMT([+-])(\d+)(?::(\d+))?/);
  if (!m) return 0;
  const sign = m[1] === "-" ? -1 : 1;
  const hours = Number(m[2]);
  const mins = Number(m[3] ?? 0);
  return sign * (hours * 60 + mins);
}

function toSqlUtc(d: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return (
    `${d.getUTCFullYear()}-${p(d.getUTCMonth() + 1)}-${p(d.getUTCDate())} ` +
    `${p(d.getUTCHours())}:${p(d.getUTCMinutes())}:${p(d.getUTCSeconds())}`
  );
}

function tzDayToUtcRange(day: string, tz: string): { startUtc: string; endUtc: string } {
  const startMs = tzMidnightUtcMs(day, tz);
  const nextDay = new Date(Date.parse(`${day}T00:00:00Z`) + 86_400_000).toISOString().slice(0, 10);
  return {
    startUtc: toSqlUtc(new Date(startMs)),
    endUtc: toSqlUtc(new Date(tzMidnightUtcMs(nextDay, tz))),
  };
}

export function tzMidnightUtcMs(day: string, tz: string): number {
  const base = Date.parse(`${day}T00:00:00Z`);
  const guess = base - tzOffsetMinutes(new Date(base), tz) * 60_000;
  return base - tzOffsetMinutes(new Date(guess), tz) * 60_000;
}

export function listAuditDays(): string[] {
  const tz = getPanelTimezone();
  const firstFrom = db().prepare(`SELECT MIN(ts) AS ts FROM audit_log WHERE ts >= ?`);
  const lastBefore = db().prepare(`SELECT MAX(ts) AS ts FROM audit_log WHERE ts < ?`);
  const tzDays = new Set<string>();
  let last = (db().prepare(`SELECT MAX(ts) AS ts FROM audit_log`).get() as { ts: string | null }).ts;
  while (last) {
    const utcDay = last.slice(0, 10);
    const first = (firstFrom.get(utcDay) as { ts: string }).ts;
    tzDays.add(toTzDay(parseUtcTimestamp(first), tz));
    tzDays.add(toTzDay(parseUtcTimestamp(last), tz));
    last = (lastBefore.get(utcDay) as { ts: string | null }).ts;
  }
  return [...tzDays].sort().reverse();
}

export function listAuditForDay(day: string, limit = 2000): AuditRow[] {
  const { startUtc, endUtc } = tzDayToUtcRange(day, getPanelTimezone());
  return db()
    .prepare(
      `${AUDIT_SELECT}
        WHERE a.ts >= ? AND a.ts < ?
        ORDER BY a.id DESC
        LIMIT ?`,
    )
    .all(startUtc, endUtc, limit) as AuditRow[];
}

export function formatLongDay(day: string): string {
  const d = new Date(`${day}T12:00:00Z`);
  if (Number.isNaN(d.getTime())) return day;
  return d.toLocaleDateString(undefined, {
    weekday: "long",
    year: "numeric",
    month: "long",
    day: "numeric",
    timeZone: "UTC",
  });
}

export function formatAuditTs(utcTs: string): string {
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
  return fmt.format(parseUtcTimestamp(utcTs));
}
