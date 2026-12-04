"use client";

import { useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import StatusBadge from "@/components/StatusBadge/StatusBadge";

const POLL_MS = 5_000;
const MAX_MS = 15 * 60 * 1000;

type Waiter = { started: number; refresh: () => void; giveUp: () => void };

const waiters = new Set<Waiter>();
let timer: number | null = null;

function stopIfIdle() {
  if (waiters.size === 0 && timer !== null) {
    window.clearInterval(timer);
    timer = null;
  }
}

function tick() {
  const now = Date.now();
  let refresh: (() => void) | null = null;
  for (const w of waiters) {
    if (now - w.started > MAX_MS) {
      waiters.delete(w);
      w.giveUp();
    } else {
      refresh = w.refresh;
    }
  }
  stopIfIdle();
  refresh?.();
}

function wait(w: Waiter): () => void {
  waiters.add(w);
  if (timer === null) timer = window.setInterval(tick, POLL_MS);
  return () => {
    waiters.delete(w);
    stopIfIdle();
  };
}

export default function SslIssuingBadge({ label = "issuing..." }: { label?: string }) {
  const router = useRouter();
  const [stale, setStale] = useState(false);

  useEffect(
    () =>
      wait({
        started: Date.now(),
        refresh: () => router.refresh(),
        giveUp: () => setStale(true),
      }),
    [router],
  );

  return (
    <StatusBadge
      text={stale ? `${label} (taking long, reload to check)` : label}
      tone="warn"
    />
  );
}
