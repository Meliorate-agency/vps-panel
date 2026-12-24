"use client";

import { useEffect, useState } from "react";
import styles from "./HealthChart.module.css";

type Sample = { ts: number; v: number };

export default function HealthChart({
  fetchValue,
  label,
  color = "var(--accent)",
  intervalMs = 2000,
  max = 60,
  scaleMax,
  unit = "",
}: {
  fetchValue: () => Promise<number | null>;
  label: string;
  color?: string;
  intervalMs?: number;
  max?: number;
  scaleMax?: number;
  unit?: string;
}) {
  const [samples, setSamples] = useState<Sample[]>([]);
  const [unread, setUnread] = useState(false);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function tick() {
      try {
        const v = await fetchValue();
        if (cancelled) return;
        setUnread(v === null);
        if (v !== null) {
          setSamples((prev) => {
            const next = [...prev, { ts: Date.now(), v }];
            return next.slice(-max);
          });
        }
      } catch {
        if (!cancelled) setUnread(true);
      }
      if (!cancelled) timer = setTimeout(tick, intervalMs);
    }
    tick();
    return () => {
      cancelled = true;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [fetchValue, intervalMs, max]);

  const w = 600;
  const h = 80;
  const top = scaleMax ?? niceMax(Math.max(...samples.map((s) => s.v), 0));
  const y = (v: number) => h - (Math.min(v, top) / top) * (h - 4) - 2;
  const points = samples
    .map((s, i) => `${((i / Math.max(samples.length - 1, 1)) * w).toFixed(1)},${y(s.v).toFixed(1)}`)
    .join(" ");

  const last = samples.at(-1)?.v;
  const reading = unread
    ? "No reading"
    : last === undefined
      ? "-"
      : `${last.toFixed(unit === "%" ? 1 : 2)}${unit}`;

  return (
    <div className={styles.box}>
      <div className={styles.head}>
        <span className={styles.label}>{label}</span>
        <span className={styles.value}>{reading}</span>
      </div>
      <svg viewBox={`0 0 ${w} ${h}`} preserveAspectRatio="none" className={styles.svg}>
        <line x1="0" y1={y(top / 2)} x2={w} y2={y(top / 2)} className={styles.grid} />
        {samples.length > 1 && (
          <>
            <polyline
              points={`0,${h} ${points} ${w},${h}`}
              fill={color}
              fillOpacity="0.1"
              stroke="none"
            />
            <polyline
              points={points}
              fill="none"
              stroke={color}
              strokeWidth="1.5"
              strokeLinejoin="round"
            />
          </>
        )}
      </svg>
      <div className={styles.scale}>
        0 to {top.toFixed(top < 10 ? 1 : 0)}
        {unit}
      </div>
    </div>
  );
}

function niceMax(v: number): number {
  if (!Number.isFinite(v) || v <= 0) return 1;
  const target = v * 1.15;
  const magnitude = 10 ** Math.floor(Math.log10(target));
  for (const step of [1, 2, 5, 10]) {
    if (step * magnitude >= target) return step * magnitude;
  }
  return 10 * magnitude;
}
