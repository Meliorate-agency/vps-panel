"use client";

import Link from "next/link";
import { useEffect, useState, useTransition } from "react";
import { useRouter } from "next/navigation";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import styles from "@/components/page.module.css";
import type { BackupEvery, BackupStatus } from "@/lib/agent";
import { EVERY_OPTIONS, KEEP_MAX, KEEP_MIN, WEEKDAYS, bytes, runTimes, when } from "@/lib/backups";
import { saveScheduleAction } from "@/server-actions/backups";
import local from "./backups.module.css";

const OUTCOME = {
  ok: { text: "Worked", tone: "ok" },
  partial: { text: "Finished with problems", tone: "warn" },
  failed: { text: "Failed", tone: "danger" },
} as const;

export default function ScheduleSection({ status, canManage }: { status: BackupStatus; canManage: boolean }) {
  const router = useRouter();
  const [enabled, setEnabled] = useState(status.enabled);
  const [every, setEvery] = useState<BackupEvery>(status.every);
  const [time, setTime] = useState(status.time);
  const [weekday, setWeekday] = useState(status.weekday);
  const [newest, setNewest] = useState(status.keep > 0);
  const [keep, setKeep] = useState(String(status.keep || 14));
  const [error, setError] = useState<string | null>(null);
  const [pending, start] = useTransition();

  const last = status.last;
  const running = !!last && !last.finished_at;
  const working = running || status.offsite.copying;
  useEffect(() => {
    if (!working) return;
    const timer = setInterval(() => {
      if (document.visibilityState === "visible") router.refresh();
    }, 5000);
    return () => clearInterval(timer);
  }, [working, router]);

  const wantedKeep = newest ? Number(keep) : 0;
  const changed =
    enabled !== status.enabled ||
    (enabled &&
      (every !== status.every ||
        time !== status.time ||
        (every === "week" && weekday !== status.weekday) ||
        wantedKeep !== status.keep));

  const save = () =>
    start(async () => {
      setError(null);
      if (enabled && newest && !(Number.isInteger(wantedKeep) && wantedKeep >= KEEP_MIN && wantedKeep <= KEEP_MAX)) {
        setError(`Keep between ${KEEP_MIN} and ${KEEP_MAX} backups.`);
        return;
      }
      const r = await saveScheduleAction(enabled ? { enabled, every, time, weekday, keep: wantedKeep } : { enabled });
      if (!r.ok) setError(r.error);
    });

  const times = runTimes(every, time);
  return (
    <div className={`${styles.section} ${local.area}`}>
      <h2 className={styles.sectionTitle}>Automatic backups</h2>
      <label className={local.toggle}>
        <input
          type="checkbox"
          checked={enabled}
          disabled={!canManage || pending}
          onChange={(e) => setEnabled(e.target.checked)}
        />
        Make backups automatically
      </label>
      {enabled && (
        <>
          <div className={styles.formRow} style={{ marginTop: 8 }}>
            <label className={styles.field}>
              How often
              <select
                className={styles.select}
                value={every}
                disabled={!canManage || pending}
                onChange={(e) => setEvery(e.target.value as BackupEvery)}
              >
                {EVERY_OPTIONS.map((o) => (
                  <option key={o.value} value={o.value}>
                    {o.label}
                  </option>
                ))}
              </select>
            </label>
            {every === "week" && (
              <label className={styles.field}>
                Day
                <select
                  className={styles.select}
                  value={weekday}
                  disabled={!canManage || pending}
                  onChange={(e) => setWeekday(Number(e.target.value))}
                >
                  {WEEKDAYS.map((d, i) => (
                    <option key={d} value={i}>
                      {d}
                    </option>
                  ))}
                </select>
              </label>
            )}
            <label className={styles.field}>
              {times.length > 1 ? "One of the times" : "Time"}
              <input
                type="time"
                className={styles.input}
                value={time}
                required
                disabled={!canManage || pending}
                onChange={(e) => setTime(e.target.value.slice(0, 5))}
              />
            </label>
            <label className={styles.field}>
              Keep
              <select
                className={styles.select}
                value={newest ? "newest" : "usual"}
                disabled={!canManage || pending}
                onChange={(e) => setNewest(e.target.value === "newest")}
              >
                <option value="usual">7 daily, 4 weekly and 6 monthly backups</option>
                <option value="newest">Only the newest backups</option>
              </select>
            </label>
            {newest && (
              <label className={styles.field}>
                How many
                <input
                  type="number"
                  inputMode="numeric"
                  className={styles.input}
                  min={KEEP_MIN}
                  max={KEEP_MAX}
                  value={keep}
                  disabled={!canManage || pending}
                  onChange={(e) => setKeep(e.target.value)}
                />
              </label>
            )}
          </div>
          <p className={local.hint}>
            {times.length > 1 && `Runs at ${times.slice(0, -1).join(", ")} and ${times[times.length - 1]}. `}
            Times are in the server&apos;s time zone, {status.time_zone.replace(/_/g, " ")}.
            {newest && " Older backups are removed after the next one has worked, also when you start it yourself."}
          </p>
        </>
      )}
      {error && (
        <div role="alert" className={styles.error}>
          {error}
        </div>
      )}
      {changed && canManage && (
        <div className={local.buttons} style={{ marginTop: 0 }}>
          <button type="button" className={styles.btn} disabled={pending} onClick={save}>
            {pending ? "Saving..." : "Save"}
          </button>
        </div>
      )}
      <dl className={local.facts}>
        {status.next_at && !running && (
          <div className={local.fact}>
            <dt>Next backup</dt>
            <dd>{when(status.next_at, status.time_zone)}</dd>
          </div>
        )}
        {last && (
          <div className={local.fact}>
            <dt>Last backup</dt>
            <dd>
              {running ? (
                <>
                  Running since {when(last.started_at, status.time_zone)}.{" "}
                </>
              ) : (
                <>
                  {when(last.started_at, status.time_zone)}{" "}
                  <StatusBadge {...OUTCOME[last.outcome ?? "failed"]} />{" "}
                </>
              )}
              {last.automatic ? "Started automatically. " : "Started by hand. "}
              <Link href={`/tasks/${encodeURIComponent(last.task_id)}`}>See its log</Link>
              {last.message && <div className={last.outcome === "failed" ? local.problem : undefined}>{last.message}</div>}
            </dd>
          </div>
        )}
        {last?.total_bytes != null && (
          <div className={local.fact}>
            <dt>Size</dt>
            <dd>
              {bytes(last.total_bytes)} saved
              {last.added_bytes != null && `, ${bytes(last.added_bytes)} of it new`}
              {status.repository_bytes != null && `. All backups together take ${bytes(status.repository_bytes)} on this server`}.
            </dd>
          </div>
        )}
      </dl>
    </div>
  );
}
