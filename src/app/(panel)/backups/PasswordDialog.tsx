"use client";

import { useState, useTransition } from "react";
import ConfirmDialog from "@/components/ConfirmDialog/ConfirmDialog";
import styles from "@/components/page.module.css";
import type { BackupPassword } from "@/lib/agent";
import { restoreCommands } from "@/lib/backups";
import { copyText } from "@/lib/clipboard";
import { showBackupPasswordAction } from "@/server-actions/backups";
import local from "./backups.module.css";

export default function PasswordDialog({
  offsite,
  totpRequired,
  onClose,
}: {
  offsite: boolean;
  totpRequired: boolean;
  onClose: () => void;
}) {
  const [password, setPassword] = useState("");
  const [totp, setTotp] = useState("");
  const [shown, setShown] = useState<BackupPassword | null>(null);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pending, start] = useTransition();

  const show = () =>
    start(async () => {
      setError(null);
      const r = await showBackupPasswordAction(password, totp);
      if (!r.ok) {
        setError(r.error);
        return;
      }
      setPassword("");
      setTotp("");
      setShown(r);
    });

  return (
    <ConfirmDialog
      open
      wide
      title="What to keep outside this server"
      confirmLabel={pending ? "Checking..." : "Show the backup password"}
      hideActions={shown !== null}
      pending={pending}
      onConfirm={show}
      onCancel={onClose}
    >
      <div className={`${local.stack} ${local.area}`}>
        <p>
          Every backup is locked with one password. It is only stored on this server, so if the server is lost,
          nobody can open the backups without a copy of it. Keep these somewhere else, for example in a password
          manager:
        </p>
        <ul>
          <li>the backup password</li>
          {offsite && <li>the address, bucket and folder of the copy</li>}
          {offsite && <li>the access key and the secret key, or your sign-in at the storage provider</li>}
        </ul>
        {!shown ? (
          <>
            <label className={styles.field}>
              Your panel password
              <input
                className={styles.input}
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                autoComplete="current-password"
              />
            </label>
            {totpRequired && (
              <label className={styles.field}>
                Two-factor code
                <input
                  className={styles.input}
                  value={totp}
                  onChange={(e) => setTotp(e.target.value)}
                  inputMode="numeric"
                  autoComplete="one-time-code"
                  maxLength={8}
                />
              </label>
            )}
            {error && (
              <div role="alert" className={styles.error}>
                {error}
              </div>
            )}
          </>
        ) : (
          <>
            <div>
              <div className={styles.muted}>Backup password</div>
              <span className={`${styles.code} ${local.password}`}>{shown.password}</span>
            </div>
            <div className={local.buttons} style={{ marginTop: 0 }}>
              <button
                type="button"
                className={styles.btn}
                onClick={async () => setCopied(await copyText(shown.password))}
              >
                {copied ? "Copied" : "Copy password"}
              </button>
              <button type="button" className={styles.btnGhost} onClick={onClose}>
                Close
              </button>
            </div>
            {shown.repository && (
              <>
                <p>
                  To get your files back without this server, install the program restic on any Linux computer and
                  run these lines with your own password and keys. The files land in the folder restored.
                </p>
                <pre className={styles.log}>{restoreCommands(shown.repository, shown.region)}</pre>
              </>
            )}
          </>
        )}
      </div>
    </ConfirmDialog>
  );
}
