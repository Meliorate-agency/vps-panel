"use client";

import { useState, useTransition } from "react";
import { useRouter } from "next/navigation";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import type { DockerImageStatus } from "@/lib/agent";
import styles from "@/components/page.module.css";
import type { ActionResult } from "@/server-actions/apps";
import RecheckButton from "./RecheckButton";

type UpdateResult = { ok: true; taskId: string } | { ok: false; error: string };

export default function ImageStatusBadge({
  appName,
  status,
  updateAction,
  refreshAction,
}: {
  appName: string;
  status: DockerImageStatus | undefined;
  updateAction: (name: string) => Promise<UpdateResult>;
  refreshAction: (name: string) => Promise<ActionResult<DockerImageStatus>>;
}) {
  const router = useRouter();
  const [pending, startTransition] = useTransition();
  const [error, setError] = useState<string | null>(null);
  const [rechecking, startRecheck] = useTransition();
  const [recheckError, setRecheckError] = useState<string | null>(null);
  const [rechecked, setRechecked] = useState<{
    base: DockerImageStatus | undefined;
    status: DockerImageStatus;
  } | null>(null);
  const live = rechecked && rechecked.base === status ? rechecked.status : status;

  const recheck = () => {
    setRecheckError(null);
    startRecheck(async () => {
      const r = await refreshAction(appName);
      if (!r.ok || !r.data) {
        setRecheckError(r.ok ? "no data" : r.error);
        return;
      }
      setRechecked({ base: status, status: r.data });
    });
  };

  if (!live || live.update_available === null) {
    return (
      <span className={styles.muted} title={live?.error ?? "could not check the registry"}>
        not checked
      </span>
    );
  }
  if (!live.update_available) {
    return (
      <span style={{ display: "inline-flex", alignItems: "center", gap: 4, whiteSpace: "nowrap" }}>
        <span title={`${live.image} is the newest build of its tag`}>
          <StatusBadge text="up to date" tone="ok" />
        </span>
        <RecheckButton
          onClick={recheck}
          pending={rechecking}
          error={recheckError}
          label={`Check ${appName} for a newer image again`}
        />
      </span>
    );
  }
  return (
    <button
      type="button"
      className={styles.btnGhost}
      disabled={pending}
      title={error ?? `A newer build of ${live.image} is available: pull it and restart on it`}
      style={{ color: error ? "var(--danger, #ff4d6d)" : "var(--warn, #ffc400)", whiteSpace: "nowrap" }}
      onClick={() => {
        setError(null);
        startTransition(async () => {
          const r = await updateAction(appName);
          if (r.ok) router.push(`/tasks/${encodeURIComponent(r.taskId)}`);
          else setError(r.error);
        });
      }}
    >
      {pending ? "Starting…" : error ? "Update failed" : "Update available"}
    </button>
  );
}
