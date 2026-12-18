"use client";

import { useState, useTransition } from "react";
import Link from "next/link";
import type { AppUpdateOutcome } from "@/lib/agent";
import { dismissUpdateAllResultAction, stopAppUpdateQueueAction } from "@/server-actions/apps";
import { useUpdateQueue } from "./UpdateQueueContext";
import styles from "./UpdateQueueStrip.module.css";

const RESULT_TEXT: Record<AppUpdateOutcome["result"], string> = {
  updated: "updated",
  up_to_date: "up to date",
  failed: "failed",
  skipped: "skipped",
};

export default function UpdateQueueStrip({
  dismissedTaskId,
  canManage,
}: {
  dismissedTaskId: string;
  canManage: boolean;
}) {
  const { queue, setQueue, starting, setStarting } = useUpdateQueue();
  const [dismissed, setDismissed] = useState(dismissedTaskId);
  const [error, setError] = useState<string | null>(null);
  const [stopping, startStop] = useTransition();
  const running = queue?.running ?? false;

  if (starting && (starting.error || !running)) {
    const n = starting.names?.length ?? 0;
    const what = starting.names === null ? "all apps" : `${n} selected ${n === 1 ? "app" : "apps"}`;
    return (
      <div className={`${styles.strip} ${starting.error ? styles.failed : styles.running}`} role="status" aria-live="polite">
        <div className={styles.row}>
          {!starting.error && <span className={styles.spinner} aria-hidden="true" />}
          <div className={styles.text}>
            {starting.error ? (
              <>
                <strong>Could not start the update queue:</strong> {starting.error}
              </>
            ) : (
              <>
                <strong>Starting the update queue</strong> for {what}...
                {starting.names && starting.names.length > 0 && (
                  <span className={styles.dim}>
                    {" "}
                    {starting.names.slice(0, 4).join(", ")}
                    {starting.names.length > 4 ? `, +${starting.names.length - 4} more` : ""}.
                  </span>
                )}
              </>
            )}
          </div>
          {starting.error && (
            <div className={styles.buttons}>
              <button
                type="button"
                className={styles.close}
                onClick={() => setStarting(null)}
                aria-label="Dismiss"
                title="Dismiss"
              >
                ×
              </button>
            </div>
          )}
        </div>
      </div>
    );
  }

  if (!queue || !queue.task_id) return null;
  if (!running && (queue.done.length === 0 || dismissed === queue.task_id)) return null;

  const stop = () => {
    setError(null);
    startStop(async () => {
      const res = await stopAppUpdateQueueAction();
      if (res.ok) setQueue(res.queue);
      else setError(res.error);
    });
  };

  const dismiss = () => {
    const id = queue.task_id ?? "";
    setDismissed(id);
    void dismissUpdateAllResultAction(id);
  };

  const count = (r: AppUpdateOutcome["result"]) => queue.done.filter((o) => o.result === r).length;
  const failed = count("failed");
  const total = queue.done.length + queue.waiting.length + (queue.current ? 1 : 0);
  const notable = queue.done.filter((o) => o.result !== "up_to_date");
  const tone = running ? styles.running : failed > 0 ? styles.failed : styles.finished;

  return (
    <div className={`${styles.strip} ${tone}`} role="status" aria-live="polite">
      <div className={styles.row}>
        {running && <span className={styles.spinner} aria-hidden="true" />}
        <div className={styles.text}>
          {running ? (
            <>
              <strong>Update queue:</strong> {queue.done.length} of {total} {total === 1 ? "app" : "apps"} done.
              {queue.current && (
                <>
                  {" "}
                  Now <strong>{queue.current.name}</strong> (
                  {queue.current.step === "updating" ? "updating" : "checking for something new"}
                  {queue.current.task_id && (
                    <>
                      , <Link href={`/tasks/${queue.current.task_id}`}>its log</Link>
                    </>
                  )}
                  ).
                </>
              )}
              {queue.waiting.length > 0 && (
                <span className={styles.dim}>
                  {" "}
                  Next: {queue.waiting.slice(0, 4).join(", ")}
                  {queue.waiting.length > 4 ? `, +${queue.waiting.length - 4} more` : ""}.
                </span>
              )}
              {starting?.names && starting.names.length > 0 && (
                <span className={styles.dim}> Adding {starting.names.join(", ")} to the queue...</span>
              )}
            </>
          ) : (
            <>
              <strong>Update queue finished:</strong> {count("updated")} updated, {count("up_to_date")} up to date
              {count("skipped") > 0 ? `, ${count("skipped")} skipped` : ""}
              {failed > 0 ? `, ${failed} failed` : ""}.
            </>
          )}
        </div>
        <div className={styles.buttons}>
          <Link href={`/tasks/${queue.task_id}`} className={styles.linkBtn}>
            Queue log
          </Link>
          {running && canManage && queue.waiting.length > 0 && (
            <button type="button" className={styles.btn} onClick={stop} disabled={stopping}>
              {stopping ? "Stopping..." : "Stop after this one"}
            </button>
          )}
          {!running && (
            <button type="button" className={styles.close} onClick={dismiss} aria-label="Dismiss" title="Dismiss">
              ×
            </button>
          )}
        </div>
      </div>
      {error && <div className={styles.error}>{error}</div>}
      {notable.length > 0 && (
        <ul className={styles.list}>
          {notable.map((o) => (
            <li key={o.name} className={o.result === "failed" ? styles.itemFailed : undefined}>
              <strong>{o.name}</strong>: {RESULT_TEXT[o.result]}
              {o.detail ? ` - ${o.detail}` : ""}
              {o.task_id && (
                <>
                  {" "}
                  (<Link href={`/tasks/${o.task_id}`}>log</Link>)
                </>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
