"use client";

import { useEffect, useRef, useSyncExternalStore } from "react";
import { createPortal } from "react-dom";
import pageStyles from "@/components/page.module.css";
import styles from "./ConfirmDialog.module.css";

const noSubscribe = () => () => {};

type Props = {
  open: boolean;
  title: string;
  children: React.ReactNode;
  confirmLabel?: string;
  cancelLabel?: string;
  tone?: "default" | "danger";
  pending?: boolean;
  hideActions?: boolean;
  lockDismiss?: boolean;
  wide?: boolean;
  onConfirm: () => void;
  onCancel: () => void;
};

export default function ConfirmDialog({
  open,
  title,
  children,
  confirmLabel = "Confirm",
  cancelLabel = "Cancel",
  tone = "default",
  pending = false,
  hideActions = false,
  lockDismiss = false,
  wide = false,
  onConfirm,
  onCancel,
}: Props) {
  const confirmBtn = useRef<HTMLButtonElement>(null);
  const pressedBackdrop = useRef(false);
  const onCancelRef = useRef(onCancel);
  onCancelRef.current = onCancel;

  useEffect(() => {
    if (open && !hideActions) confirmBtn.current?.focus();
  }, [open, hideActions]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !pending && !lockDismiss) onCancelRef.current();
    };
    window.addEventListener("keydown", onKey);
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    return () => {
      window.removeEventListener("keydown", onKey);
      document.body.style.overflow = prevOverflow;
    };
  }, [open, pending, lockDismiss]);

  const canPortal = useSyncExternalStore(
    noSubscribe,
    () => true,
    () => false,
  );

  if (!open) return null;

  const dialog = (
    <div
      className={styles.backdrop}
      onMouseDown={(e) => {
        pressedBackdrop.current = e.target === e.currentTarget;
      }}
      onClick={() => {
        if (pressedBackdrop.current && !pending && !lockDismiss) onCancel();
      }}
      role="dialog"
      aria-modal="true"
      aria-labelledby="confirm-dialog-title"
    >
      <div
        className={`${styles.dialog} ${wide ? styles.wide : ""}`}
        onClick={(e) => e.stopPropagation()}
      >
        {!lockDismiss && (
          <button
            type="button"
            className={styles.closeBtn}
            onClick={onCancel}
            disabled={pending}
            aria-label="Close dialog"
            title="Close"
          >
            <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
              <path d="M3 3L13 13M13 3L3 13" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
            </svg>
          </button>
        )}
        <h3 id="confirm-dialog-title" className={styles.title}>
          {title}
        </h3>
        <div className={styles.body}>{children}</div>
        {!hideActions && (
          <div className={styles.actions}>
            <button
              type="button"
              className={pageStyles.btnGhost}
              onClick={onCancel}
              disabled={pending}
            >
              {cancelLabel}
            </button>
            <button
              ref={confirmBtn}
              type="button"
              className={tone === "danger" ? pageStyles.btnDanger : pageStyles.btn}
              onClick={onConfirm}
              disabled={pending}
              aria-busy={pending}
            >
              {pending ? "..." : confirmLabel}
            </button>
          </div>
        )}
      </div>
    </div>
  );
  return canPortal ? createPortal(dialog, document.body) : dialog;
}
