"use client";

import { useEffect, useRef, useState, useTransition } from "react";
import { useRouter } from "next/navigation";
import ConfirmDialog from "@/components/ConfirmDialog/ConfirmDialog";
import styles from "@/components/page.module.css";
import { useFormActionState } from "@/lib/useFormActionState";

type Result = { ok: true } | { ok: false; error: string };
type DeleteResult = { ok: true } | { ok: false; error: string; needsForce?: boolean };

type Props = {
  name: string;
  home: string;
  resetAction: (prev: Result | null, fd: FormData) => Promise<Result>;
  deleteAction: (removeHome: boolean, force: boolean) => Promise<DeleteResult>;
};

export default function SystemUserActions({
  name,
  home,
  resetAction,
  deleteAction,
}: Props) {
  const router = useRouter();

  const [resetOpen, setResetOpen] = useState(false);
  const [revealed, setRevealed] = useState(false);
  const formRef = useRef<HTMLFormElement>(null);
  const [resetState, resetFormAction, resetPending, keepRef] = useFormActionState<
    Result | null
  >(resetAction, null, formRef);
  const [openedWith, setOpenedWith] = useState<Result | null>(null);
  const result = resetState !== openedWith ? resetState : null;

  useEffect(() => {
    if (result?.ok === true && resetOpen) {
      const t = setTimeout(() => {
        setResetOpen(false);
        setRevealed(false);
        formRef.current?.reset();
      }, 900);
      return () => clearTimeout(t);
    }
  }, [result, resetOpen]);

  const [deleteOpen, setDeleteOpen] = useState(false);
  const [removeHome, setRemoveHome] = useState(false);
  const [deletePending, startDelete] = useTransition();
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [deleteAnyway, setDeleteAnyway] = useState(false);

  const onConfirmDelete = () => {
    setDeleteError(null);
    startDelete(async () => {
      try {
        const res = await deleteAction(removeHome, deleteAnyway);
        if (!res.ok) {
          setDeleteError(res.error);
          setDeleteAnyway(res.needsForce === true);
          return;
        }
        router.refresh();
        setDeleteOpen(false);
        setRemoveHome(false);
      } catch (e: unknown) {
        const msg = e instanceof Error ? e.message : String(e);
        setDeleteError(msg);
      }
    });
  };

  return (
    <>
      <div style={{ display: "flex", gap: 6 }}>
        <button
          type="button"
          className={styles.btnGhost}
          onClick={() => {
            setRevealed(false);
            setOpenedWith(resetState);
            setResetOpen(true);
          }}
          style={{ fontSize: 12, padding: "4px 10px" }}
        >
          Reset password
        </button>
        <button
          type="button"
          className={styles.btnDanger}
          onClick={() => {
            setDeleteError(null);
            setDeleteAnyway(false);
            setRemoveHome(false);
            setDeleteOpen(true);
          }}
          style={{ fontSize: 12, padding: "4px 10px" }}
        >
          Delete
        </button>
      </div>

      <ConfirmDialog
        open={resetOpen}
        title={`Reset password for ${name}`}
        hideActions
        pending={resetPending}
        onConfirm={() => formRef.current?.requestSubmit()}
        onCancel={() => {
          if (resetPending) return;
          setResetOpen(false);
          setRevealed(false);
        }}
      >
        <p style={{ marginTop: 0 }}>
          Pipes <span className={styles.code}>{name}:&lt;pw&gt;</span> into{" "}
          <span className={styles.code}>chpasswd</span> as root. SSH password
          login still depends on{" "}
          <span className={styles.code}>PasswordAuthentication</span> in
          sshd_config (see{" "}
          <a href="/settings#ssh-server" className={styles.code}>
            /settings → SSH server
          </a>
          ).
        </p>
        <form ref={keepRef} action={resetFormAction}>
          <div className={styles.formRow}>
            <label className={styles.field}>
              New password
              <input
                name="password"
                type={revealed ? "text" : "password"}
                className={styles.input}
                autoComplete="new-password"
                minLength={12}
                required
              />
            </label>
            <label className={styles.field}>
              Confirm
              <input
                name="confirm"
                type={revealed ? "text" : "password"}
                className={styles.input}
                autoComplete="new-password"
                minLength={12}
                required
              />
            </label>
          </div>
          <label className={styles.checkbox} style={{ marginBottom: 8 }}>
            <input
              type="checkbox"
              checked={revealed}
              onChange={(e) => setRevealed(e.target.checked)}
            />
            Show passwords
          </label>

          {result?.ok === false && (
            <div className={styles.error} style={{ marginBottom: 10 }}>
              {result.error}
            </div>
          )}
          {result?.ok === true && (
            <div className={styles.notice} style={{ marginBottom: 10 }}>
              Password reset.
            </div>
          )}

          <div
            style={{
              display: "flex",
              justifyContent: "flex-end",
              gap: 8,
              marginTop: 12,
            }}
          >
            <button
              type="button"
              className={styles.btnGhost}
              onClick={() => {
                if (resetPending) return;
                setResetOpen(false);
                setRevealed(false);
              }}
              disabled={resetPending}
            >
              Close
            </button>
            <button
              type="submit"
              className={styles.btn}
              disabled={resetPending}
            >
              {resetPending ? "Resetting..." : "Reset password"}
            </button>
          </div>
        </form>
      </ConfirmDialog>

      <ConfirmDialog
        open={deleteOpen}
        title={`Delete Linux user ${name}?`}
        confirmLabel={deleteAnyway ? "Delete anyway" : "Delete user"}
        cancelLabel="Cancel"
        tone="danger"
        pending={deletePending}
        onConfirm={onConfirmDelete}
        onCancel={() => {
          if (deletePending) return;
          setDeleteOpen(false);
          setRemoveHome(false);
        }}
      >
        <p style={{ marginTop: 0 }}>
          Runs <span className={styles.code}>userdel</span> on the host. Any
          processes owned by this user are sent SIGKILL first so userdel
          won&apos;t refuse with &quot;currently logged in&quot;.
        </p>
        <div
          style={{
            background: "var(--bg-elev-2)",
            border: "1px solid var(--border)",
            borderRadius: 6,
            padding: "10px 12px",
            fontSize: 12,
            fontFamily: "var(--mono)",
            marginTop: 10,
            wordBreak: "break-all",
          }}
        >
          <div>
            <strong style={{ fontFamily: "inherit" }}>User:</strong> {name}
          </div>
          <div>
            <strong style={{ fontFamily: "inherit" }}>Home:</strong> {home}
          </div>
        </div>
        <label className={styles.checkbox} style={{ marginTop: 12 }}>
          <input
            type="checkbox"
            checked={removeHome}
            onChange={(e) => setRemoveHome(e.target.checked)}
            disabled={deletePending}
          />
          Also delete <span className={styles.code}>{home}</span> and the mail
          spool (<span className={styles.code}>userdel -r</span>)
        </label>
        {deleteError && (
          <div className={styles.error} style={{ marginTop: 10 }}>
            {deleteError}
          </div>
        )}
      </ConfirmDialog>
    </>
  );
}
