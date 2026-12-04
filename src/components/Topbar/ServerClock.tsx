"use client";

import { useEffect, useMemo, useState } from "react";
import styles from "./Topbar.module.css";

export default function ServerClock({
  initialServerMs,
  timezone,
}: {
  initialServerMs: number;
  timezone: string;
}) {
  const [now, setNow] = useState<Date | null>(null);

  const fmts = useMemo(
    () => ({
      time: new Intl.DateTimeFormat("en-GB", {
        timeZone: timezone,
        hour: "2-digit",
        minute: "2-digit",
        second: "2-digit",
        hour12: false,
      }),
      date: new Intl.DateTimeFormat("en-GB", {
        timeZone: timezone,
        weekday: "short",
        day: "numeric",
        month: "short",
      }),
      zone: new Intl.DateTimeFormat("en-GB", {
        timeZone: timezone,
        timeZoneName: "short",
      }),
    }),
    [timezone],
  );

  useEffect(() => {
    const offset = initialServerMs - Date.now();
    const tick = () => setNow(new Date(Date.now() + offset));
    tick();
    const id = setInterval(tick, 1000);
    return () => clearInterval(id);
  }, [initialServerMs]);

  if (!now) return <span className={styles.serverClock} aria-hidden />;

  const zone = zoneAbbr(fmts.zone, now);
  return (
    <span
      className={styles.serverClock}
      title={`Server time (${timezone} · ${zone})`}
    >
      <span className={styles.serverClockDate}>{fmts.date.format(now)}</span>
      <span className={styles.serverClockTime}>{fmts.time.format(now)}</span>
      <span className={styles.serverClockZone}>{zone}</span>
    </span>
  );
}

function zoneAbbr(fmt: Intl.DateTimeFormat, d: Date): string {
  const parts = fmt.formatToParts(d);
  return parts.find((p) => p.type === "timeZoneName")?.value ?? "";
}
