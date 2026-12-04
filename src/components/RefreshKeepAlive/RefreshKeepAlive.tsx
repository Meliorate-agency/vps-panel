"use client";

import { useEffect } from "react";

const ACTIVITY_EVENTS = ["pointerdown", "keydown", "wheel", "touchstart"] as const;

export default function RefreshKeepAlive({ ttlSeconds }: { ttlSeconds: number }) {
  useEffect(() => {
    const minGapMs = Math.max(30_000, ttlSeconds * 250);
    let last = 0;
    const onActivity = () => {
      const now = Date.now();
      if (now - last < minGapMs) return;
      last = now;
      fetch("/api/auth/refresh", { method: "POST", credentials: "same-origin" }).catch(() => {});
    };
    for (const e of ACTIVITY_EVENTS) window.addEventListener(e, onActivity, { passive: true });
    return () => {
      for (const e of ACTIVITY_EVENTS) window.removeEventListener(e, onActivity);
    };
  }, [ttlSeconds]);
  return null;
}
