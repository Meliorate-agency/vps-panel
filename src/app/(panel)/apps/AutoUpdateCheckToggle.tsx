"use client";

import { useState, useTransition } from "react";
import styles from "./AutoUpdateCheckToggle.module.css";

export default function AutoUpdateCheckToggle({
  enabled,
  action,
}: {
  enabled: boolean;
  action: (enabled: boolean) => Promise<void>;
}) {
  const [on, setOn] = useState(enabled);
  const [pending, startTransition] = useTransition();

  const toggle = () => {
    const next = !on;
    setOn(next);
    startTransition(async () => {
      try {
        await action(next);
      } catch {
        setOn(!next);
      }
    });
  };

  return (
    <div className={styles.row}>
      <button
        type="button"
        role="switch"
        aria-checked={on}
        aria-label="Automatically check your apps for updates on page load"
        onClick={toggle}
        disabled={pending}
        className={`${styles.switch} ${on ? styles.switchOn : ""}`}
      >
        <span className={styles.knob} />
      </button>
      <span className={styles.label} onClick={pending ? undefined : toggle}>
        Automatically check your apps for updates on page load
      </span>
      <span className={styles.hint}>
        {on
          ? "— a git fetch per app (a registry check for Docker apps), every load. Quick-install apps have their own toggle in their settings."
          : "— faster loads; use each app's Check button instead"}
      </span>
    </div>
  );
}
