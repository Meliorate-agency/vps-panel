"use client";

import { useEffect, useState, useTransition } from "react";
import topbarStyles from "@/components/Topbar/Topbar.module.css";
import pageStyles from "@/components/page.module.css";
import styles from "./AppServiceControls.module.css";
import type { ActionResult } from "@/server-actions/apps";

type Kind = "start" | "stop" | "restart";

type Props = {
  startAction: () => Promise<ActionResult>;
  stopAction: () => Promise<ActionResult>;
  restartAction: () => Promise<ActionResult>;
  active: string;
  unassigned?: boolean;
};

const BUSY: Record<Kind, string> = {
  start: "Starting...",
  stop: "Stopping...",
  restart: "Restarting...",
};

const DONE: Record<Kind, string> = {
  start: "App started",
  stop: "App stopped",
  restart: "App restarted",
};

const FAILED: Record<Kind, string> = {
  start: "Start failed",
  stop: "Stop failed",
  restart: "Restart failed",
};

const SUCCESS_DISMISS_MS = 4000;

function isRedirectError(e: unknown): boolean {
  return (
    typeof e === "object" &&
    e !== null &&
    "digest" in e &&
    String((e as { digest: unknown }).digest).startsWith("NEXT_REDIRECT")
  );
}

function Spinner() {
  return (
    <svg
      className={topbarStyles.spinner}
      width="12"
      height="12"
      viewBox="0 0 24 24"
      fill="none"
      aria-hidden="true"
    >
      <circle
        cx="12"
        cy="12"
        r="9"
        stroke="currentColor"
        strokeWidth="2.5"
        strokeLinecap="round"
        strokeDasharray="42 60"
      />
    </svg>
  );
}

export default function AppServiceControls({
  startAction,
  stopAction,
  restartAction,
  active,
  unassigned = false,
}: Props) {
  const [pending, startTransition] = useTransition();
  const [running, setRunning] = useState<Kind | null>(null);
  const [notice, setNotice] = useState<{
    tone: "ok" | "error";
    text: string;
  } | null>(null);

  useEffect(() => {
    if (notice?.tone !== "ok") return;
    const t = setTimeout(() => setNotice(null), SUCCESS_DISMISS_MS);
    return () => clearTimeout(t);
  }, [notice]);

  const busy = running !== null || pending;

  const isDown = active === "inactive" || active === "failed";
  const isUp =
    active === "active" || active === "reloading" || active === "activating";

  function run(kind: Kind, action: () => Promise<ActionResult>) {
    if (busy) return;
    setNotice(null);
    setRunning(kind);
    startTransition(async () => {
      let r: ActionResult;
      try {
        r = await action();
      } catch (e: unknown) {
        if (isRedirectError(e)) return;
        r = { ok: false, error: e instanceof Error ? e.message : String(e) };
      }
      setRunning(null);
      setNotice(
        r.ok
          ? { tone: "ok", text: DONE[kind] }
          : { tone: "error", text: `${FAILED[kind]}: ${r.error}` },
      );
    });
  }

  function label(kind: Kind, idle: string) {
    if (running !== kind) return idle;
    return (
      <>
        <Spinner /> {BUSY[kind]}
      </>
    );
  }

  const tone =
    notice === null ? "" : notice.tone === "ok" ? styles.ok : styles.err;

  return (
    <>
      <span role="status" className={`${styles.pill} ${tone}`}>
        {notice ? (
          <>
            <span aria-hidden="true">{notice.tone === "ok" ? "✓" : "✕"}</span>{" "}
            {notice.text}
          </>
        ) : null}
      </span>
      <button
        type="button"
        className={`${pageStyles.btnGhost} ${styles.ctrl}`}
        disabled={busy || isUp || unassigned}
        title={
          unassigned
            ? "Assign a domain first"
            : isUp
              ? "App is already running"
              : undefined
        }
        aria-busy={running === "start"}
        onClick={() => run("start", startAction)}
      >
        {label("start", "Start")}
      </button>
      <button
        type="button"
        className={`${pageStyles.btnGhost} ${styles.ctrl}`}
        disabled={busy || isDown}
        title={isDown ? "App is not running" : undefined}
        aria-busy={running === "stop"}
        onClick={() => run("stop", stopAction)}
      >
        {label("stop", "Stop")}
      </button>
      <button
        type="button"
        className={`${pageStyles.btn} ${styles.ctrl}`}
        disabled={busy || unassigned}
        title={unassigned ? "Assign a domain first" : undefined}
        aria-busy={running === "restart"}
        onClick={() => run("restart", restartAction)}
      >
        {label("restart", "Restart")}
      </button>
    </>
  );
}
