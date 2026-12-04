import "server-only";
import { db } from "./db";
import { pruneDissolved } from "./networks/store";
import { retentionDays } from "./privacy";
import { KNOWN_ADDRESS_DAYS } from "./rateLimit";

const DAY_MS = 24 * 60 * 60 * 1000;

export function pruneAuthTables(): void {
  const conn = db();
  conn.prepare(`DELETE FROM sessions WHERE expires_at < datetime('now', '-1 day')`).run();
  conn.prepare(`DELETE FROM login_attempts WHERE success = 0 AND ts < datetime('now', '-7 days')`).run();
  conn
    .prepare(`DELETE FROM login_attempts WHERE ts < datetime('now', '-' || ? || ' days')`)
    .run(KNOWN_ADDRESS_DAYS);
}

export function pruneByRetention(): { audit: number; logins: number; tasks: number } | null {
  const days = retentionDays();
  if (days === null) return null;
  const conn = db();
  const older = `datetime('now', '-' || ? || ' days')`;
  return {
    audit: conn.prepare(`DELETE FROM audit_log WHERE ts < ${older}`).run(days).changes,
    logins: conn.prepare(`DELETE FROM login_attempts WHERE ts < ${older}`).run(days).changes,
    tasks: conn
      .prepare(`DELETE FROM tasks WHERE status NOT IN ('pending', 'running') AND started_at < ?`)
      .run(new Date(Date.now() - days * DAY_MS).toISOString()).changes,
  };
}

export function startHousekeeping(): void {
  const g = globalThis as { __panelHousekeeping?: ReturnType<typeof setInterval> };
  if (g.__panelHousekeeping) return;
  const run = () => {
    try {
      pruneAuthTables();
      pruneDissolved();
    } catch (e) {
      console.error("[housekeeping] could not prune sessions / login attempts:", e);
    }
    try {
      pruneByRetention();
    } catch (e) {
      console.error("[housekeeping] could not apply the log retention:", e);
    }
  };
  run();
  g.__panelHousekeeping = setInterval(run, DAY_MS);
  g.__panelHousekeeping.unref();
}
