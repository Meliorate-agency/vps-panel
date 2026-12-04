"use client";

import { useState } from "react";
import { createPortal } from "react-dom";
import ConfirmDialog from "@/components/ConfirmDialog/ConfirmDialog";
import styles from "@/components/page.module.css";

export default function FormDialogButton({
  label,
  title,
  children,
  className,
  buttonStyle,
}: {
  label: string;
  title: string;
  children: React.ReactNode;
  className?: string;
  buttonStyle?: React.CSSProperties;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button
        type="button"
        className={className ?? styles.btn}
        style={buttonStyle}
        onClick={() => setOpen(true)}
      >
        {label}
      </button>
      {open &&
        typeof document !== "undefined" &&
        createPortal(
          <ConfirmDialog
            open
            title={title}
            hideActions
            onConfirm={() => setOpen(false)}
            onCancel={() => setOpen(false)}
          >
            {children}
          </ConfirmDialog>,
          document.body,
        )}
    </>
  );
}
