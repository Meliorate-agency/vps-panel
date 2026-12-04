"use client";

import Link from "next/link";
import { useEffect } from "react";
import styles from "@/components/page.module.css";

export default function PanelError({
  error,
  retry,
  reset,
}: {
  error: Error & { digest?: string };
  retry?: () => void;
  reset?: () => void;
}) {
  useEffect(() => {
    console.error(error);
  }, [error]);

  return (
    <div className={styles.section} role="alert">
      <h2 className={styles.sectionTitle}>That did not work</h2>
      <p className={styles.error} style={{ marginTop: 8 }}>
        {error.digest
          ? "The action failed on the server."
          : error.message || "Something went wrong."}
      </p>
      {error.digest && (
        <p className={styles.muted} style={{ marginTop: 8 }}>
          The details are in the panel log. On the server run{" "}
          <code>journalctl -u vps-panel | grep {error.digest}</code>. Tasks the agent ran
          are listed under <Link href="/tasks">Tasks</Link>, and every change under{" "}
          <Link href="/audit">Audit</Link>.
        </p>
      )}
      <div style={{ display: "flex", gap: 8, marginTop: 12 }}>
        <button className={styles.btn} onClick={() => (retry ?? reset)?.()}>
          Try again
        </button>
        <Link className={styles.btnGhost} href="/dashboard">
          Dashboard
        </Link>
      </div>
    </div>
  );
}
