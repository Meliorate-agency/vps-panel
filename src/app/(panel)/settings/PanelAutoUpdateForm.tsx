"use client";

import Link from "next/link";
import { useState, useTransition } from "react";
import type { PanelAutoUpdateStatus } from "@/lib/panelAutoUpdate";
import styles from "./PanelAutoUpdateForm.module.css";

export default function PanelAutoUpdateForm({
  status,
  canManage,
  action,
}: {
  status: PanelAutoUpdateStatus;
  canManage: boolean;
  action: (enabled: boolean) => Promise<void>;
}) {
  const [on, setOn] = useState(status.enabled);
  const [error, setError] = useState<string | null>(null);
  const [pending, startTransition] = useTransition();
  const disabled = pending || !canManage;

  const toggle = () => {
    if (disabled) return;
    const next = !on;
    setOn(next);
    setError(null);
    startTransition(async () => {
      try {
        await action(next);
      } catch (e) {
        setOn(!next);
        setError(e instanceof Error ? e.message : "Could not save the setting.");
      }
    });
  };

  return (
    <div className={styles.wrap}>
      <div className={styles.row}>
        <button
          type="button"
          role="switch"
          aria-checked={on}
          aria-labelledby="panel-auto-update-label"
          onClick={toggle}
          disabled={disabled}
          className={`${styles.switch} ${on ? styles.switchOn : ""}`}
        >
          <span className={styles.knob} />
        </button>
        <span id="panel-auto-update-label" className={styles.label} onClick={toggle}>
          Update the panel automatically
          <span className={styles.state}>{on ? "On" : "Off"}</span>
        </span>
      </div>
      {error && <div className={styles.error}>{error}</div>}
      <div className={styles.last}>
        {status.lastCheck ? (
          <>
            <span className={styles.lastLabel}>Last check:</span> {status.lastCheck}
            {status.lastResult && <span className={styles.result}>{status.lastResult}</span>}
            {status.lastTaskId && (
              <Link href={`/tasks/${encodeURIComponent(status.lastTaskId)}`} className={styles.taskLink}>
                See the update task
              </Link>
            )}
          </>
        ) : on ? (
          "No automatic check yet. The first one runs within about 10 minutes of the agent starting."
        ) : (
          "Automatic updates are off. Use the Update button in the top bar."
        )}
      </div>
    </div>
  );
}
