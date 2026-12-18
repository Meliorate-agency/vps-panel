"use client";

import { createContext, useContext, useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import type { AppUpdateOutcome, AppUpdateQueue } from "@/lib/agent";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import { appUpdateQueueAction } from "@/server-actions/apps";
import styles from "./UpdateQueueStrip.module.css";

const POLL_MS = 2000;

export type QueueStart = { names: string[] | null; error: string | null };

type QueueState = {
  queue: AppUpdateQueue | null;
  setQueue: (q: AppUpdateQueue) => void;
  starting: QueueStart | null;
  setStarting: (s: QueueStart | null) => void;
};

const QueueContext = createContext<QueueState | null>(null);

export function useUpdateQueue(): QueueState {
  const ctx = useContext(QueueContext);
  if (!ctx) throw new Error("useUpdateQueue outside UpdateQueueProvider");
  return ctx;
}

export function UpdateQueueProvider({
  initial,
  children,
}: {
  initial: AppUpdateQueue | null;
  children: React.ReactNode;
}) {
  const router = useRouter();
  const [queue, setQueue] = useState(initial);
  const [seenInitial, setSeenInitial] = useState(initial);
  const [starting, setStarting] = useState<QueueStart | null>(null);

  if (initial !== seenInitial) {
    setSeenInitial(initial);
    setQueue(initial);
  }

  const running = queue?.running ?? false;
  useEffect(() => {
    if (!running) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const tick = async () => {
      const res = await appUpdateQueueAction().catch(() => null);
      if (cancelled) return;
      if (res?.ok) {
        setQueue(res.queue);
        if (!res.queue.running) {
          router.refresh();
          return;
        }
      }
      timer = setTimeout(tick, POLL_MS);
    };
    timer = setTimeout(tick, POLL_MS);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [running, router]);

  return <QueueContext.Provider value={{ queue, setQueue, starting, setStarting }}>{children}</QueueContext.Provider>;
}

const DONE_BADGE: Record<AppUpdateOutcome["result"], { text: string; tone: "ok" | "danger" | "muted" }> = {
  updated: { text: "updated", tone: "ok" },
  up_to_date: { text: "up to date", tone: "ok" },
  failed: { text: "update failed", tone: "danger" },
  skipped: { text: "skipped", tone: "muted" },
};

export function QueueAwareUpdates({ appName, children }: { appName: string; children: React.ReactNode }) {
  const ctx = useContext(QueueContext);
  const queue = ctx?.queue;
  const starting = ctx?.starting;
  if (starting && !starting.error && (starting.names === null || starting.names.includes(appName))) {
    const waitingNow = queue?.running && (queue.current?.name === appName || queue.waiting.includes(appName));
    if (!waitingNow) {
      return (
        <span title="Joining the update queue">
          <StatusBadge text="queued" tone="info" />
        </span>
      );
    }
  }
  if (!queue?.running) return <>{children}</>;

  if (queue.current?.name === appName) {
    return (
      <span className={styles.cell} title="This app is being updated by the update queue">
        <span className={styles.spinner} aria-hidden="true" />
        <StatusBadge text={queue.current.step === "updating" ? "updating" : "checking"} tone="info" />
      </span>
    );
  }
  const pos = queue.waiting.indexOf(appName);
  if (pos >= 0) {
    return (
      <span title={`Waiting in the update queue: ${pos + 1} of ${queue.waiting.length} still to go`}>
        <StatusBadge text={`queued #${pos + 1}`} tone="info" />
      </span>
    );
  }
  const done = queue.done.find((o) => o.name === appName);
  if (done) {
    const b = DONE_BADGE[done.result];
    return (
      <span title={done.detail || undefined}>
        <StatusBadge text={b.text} tone={b.tone} />
      </span>
    );
  }
  return <>{children}</>;
}

export function useStartUpdateQueue() {
  const { setQueue, setStarting } = useUpdateQueue();
  const router = useRouter();
  return (names: string[] | null, run: () => Promise<{ ok: true } | { ok: false; error: string }>) => {
    setStarting({ names, error: null });
    void (async () => {
      const res = await run().catch((e: unknown) => ({
        ok: false as const,
        error: e instanceof Error ? e.message : String(e),
      }));
      if (!res.ok) {
        setStarting({ names, error: res.error });
        return;
      }
      const q = await appUpdateQueueAction().catch(() => null);
      if (q?.ok) setQueue(q.queue);
      setStarting(null);
      router.refresh();
    })();
  };
}
