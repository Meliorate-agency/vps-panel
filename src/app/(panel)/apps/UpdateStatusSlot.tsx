import { Suspense } from "react";
import type { DockerImageStatus, GitStatusResp } from "@/lib/agent";
import topbarStyles from "@/components/Topbar/Topbar.module.css";
import styles from "@/components/page.module.css";
import { updateAppAction, refreshGitStatusAction, refreshImageStatusAction } from "@/server-actions/apps";
import GitStatusBadge from "./GitStatusBadge";
import ImageStatusBadge from "./ImageStatusBadge";

function Checking() {
  return (
    <span
      className={styles.muted}
      title="Checking for updates"
      style={{ display: "inline-flex", alignItems: "center", gap: 6, whiteSpace: "nowrap" }}
    >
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
      checking…
    </span>
  );
}

async function GitResolved({
  appName,
  status,
  isExternal,
  docker,
}: {
  appName: string;
  status: Promise<GitStatusResp | undefined>;
  isExternal: boolean;
  docker: boolean;
}) {
  return (
    <GitStatusBadge
      appName={appName}
      status={await status}
      isExternal={isExternal}
      updateAction={updateAppAction}
      refreshAction={refreshGitStatusAction}
      docker={docker}
    />
  );
}

async function ImageResolved({
  appName,
  status,
}: {
  appName: string;
  status: Promise<DockerImageStatus | undefined>;
}) {
  return (
    <ImageStatusBadge
      appName={appName}
      status={await status}
      updateAction={updateAppAction}
      refreshAction={refreshImageStatusAction}
    />
  );
}

export function GitStatusSlot(props: {
  appName: string;
  status: Promise<GitStatusResp | undefined>;
  isExternal: boolean;
  docker: boolean;
}) {
  return (
    <Suspense fallback={<Checking />}>
      <GitResolved {...props} />
    </Suspense>
  );
}

export function ImageStatusSlot(props: { appName: string; status: Promise<DockerImageStatus | undefined> }) {
  return (
    <Suspense fallback={<Checking />}>
      <ImageResolved {...props} />
    </Suspense>
  );
}
