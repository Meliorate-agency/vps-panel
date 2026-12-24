"use client";

import Link from "next/link";
import { useEffect, useState } from "react";
import styles from "@/components/page.module.css";
import { useFormActionState } from "@/lib/useFormActionState";

type Result = { ok: true } | { ok: false; error: string };

export default function BeforeRestartForm({
  initialValue,
  commands,
  action,
}: {
  initialValue: string;
  commands: string[];
  action: (prev: Result | null, fd: FormData) => Promise<Result>;
}) {
  const [state, formAction, pending, formRef] = useFormActionState<Result | null>(action, null);
  const [value, setValue] = useState(initialValue);

  useEffect(() => {
    setValue(initialValue);
  }, [initialValue]);

  const dirty = value !== initialValue;
  const canSave = !pending && dirty;
  const choices = initialValue && !commands.includes(initialValue) ? [initialValue, ...commands] : commands;

  return (
    <form action={formAction} ref={formRef}>
      <label className={styles.field} style={{ marginBottom: 8 }}>
        Command
        <select
          name="command"
          className={styles.select}
          value={value}
          onChange={(e) => setValue(e.target.value)}
        >
          <option value="">Off</option>
          {choices.map((c) => (
            <option key={c} value={c}>
              {c}
            </option>
          ))}
        </select>
        <span className={styles.muted} style={{ fontSize: 12, marginTop: 4 }}>
          If it fails, the previous version is put back and the app is started on it again. The
          previous version keeps running while the command runs, and changes the command made
          to a database are not undone, so a migration has to work with both versions. The
          choices are the approved commands on the <Link href="/ai-agent">MCP page</Link>.
        </span>
      </label>
      <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
        {state?.ok === false && (
          <span className={styles.error} style={{ marginRight: "auto" }}>
            {state.error}
          </span>
        )}
        {state?.ok === true && !dirty && (
          <span
            style={{
              color: "var(--ok, #4ade80)",
              fontSize: 12,
              fontWeight: 600,
              marginRight: "auto",
            }}
          >
            Saved
          </span>
        )}
        <button
          type="submit"
          disabled={!canSave}
          className={canSave ? styles.btn : undefined}
          style={
            canSave
              ? { fontSize: 13, padding: "6px 14px" }
              : {
                  fontSize: 13,
                  padding: "6px 14px",
                  background: "var(--bg-elev-2)",
                  border: "1px solid var(--border)",
                  color: "var(--text-dim)",
                  borderRadius: 6,
                  cursor: "not-allowed",
                  fontWeight: 600,
                }
          }
        >
          {pending ? "Saving…" : "Save"}
        </button>
      </div>
    </form>
  );
}
