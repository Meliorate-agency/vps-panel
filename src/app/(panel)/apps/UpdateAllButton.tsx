"use client";

import { useState } from "react";
import ConfirmDialog from "@/components/ConfirmDialog/ConfirmDialog";
import styles from "@/components/page.module.css";
import { updateAllAppsAction } from "@/server-actions/apps";
import { useStartUpdateQueue, useUpdateQueue } from "./UpdateQueueContext";

export default function UpdateAllButton({ running, appCount }: { running: boolean; appCount: number }) {
  const startQueue = useStartUpdateQueue();
  const { queue, starting } = useUpdateQueue();
  const [open, setOpen] = useState(false);
  const busy = running || !!queue?.running || (!!starting && !starting.error);

  const start = () => {
    setOpen(false);
    startQueue(null, updateAllAppsAction);
  };

  return (
    <>
      <button
        type="button"
        className={styles.btnGhost}
        onClick={() => setOpen(true)}
        disabled={busy || appCount === 0}
        title={
          busy
            ? "Update all is running - its progress is below"
            : appCount === 0
              ? "There are no apps to update"
              : "Check every app and update the ones with something new, one at a time"
        }
      >
        {busy ? "Updating apps..." : "Update all"}
      </button>
      <ConfirmDialog
        open={open}
        title="Update all apps?"
        confirmLabel="Update all"
        onConfirm={start}
        onCancel={() => setOpen(false)}
      >
        <p style={{ margin: "0 0 8px" }}>
          The panel checks each of the {appCount} {appCount === 1 ? "app" : "apps"} for something new (new commits, or
          a newer image on its registry) and updates the ones that have it, one at a time, never two at once.
        </p>
        <p className={styles.muted} style={{ margin: 0 }}>
          Each app restarts when it is updated. One whose new version fails to build or does not come up is put back
          on its previous build, and the queue goes on with the next app. You can stop the queue after the app in
          progress.
        </p>
      </ConfirmDialog>
    </>
  );
}
