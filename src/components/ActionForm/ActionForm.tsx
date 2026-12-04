"use client";

import { useState } from "react";
import styles from "@/components/page.module.css";

type Outcome = void | { ok: true } | { ok: false; error: string };

export default function ActionForm({
  action,
  children,
  className,
  style,
}: {
  action: () => Promise<Outcome>;
  children: React.ReactNode;
  className?: string;
  style?: React.CSSProperties;
}) {
  const [error, setError] = useState<string | null>(null);
  return (
    <form
      className={className}
      style={style}
      action={async () => {
        setError(null);
        const res = await action();
        if (res && !res.ok) setError(res.error);
      }}
    >
      {children}
      {error && (
        <span
          role="alert"
          className={styles.error}
          style={{ display: "inline-block", fontSize: 12, margin: "4px 0 0" }}
        >
          {error}
        </span>
      )}
    </form>
  );
}
