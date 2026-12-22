"use client";

import { useState, useTransition } from "react";
import styles from "@/components/page.module.css";
import local from "./McpCommands.module.css";

type Result = { ok: true } | { ok: false; error: string };

type Props = {
  commands: string[];
  isDefault: boolean;
  maxLength: number;
  addAction: (command: string) => Promise<Result>;
  editAction: (from: string, to: string) => Promise<Result>;
  removeAction: (command: string) => Promise<Result>;
  resetAction: () => Promise<Result>;
};

export default function McpCommandsForm({
  commands,
  isDefault,
  maxLength,
  addAction,
  editAction,
  removeAction,
  resetAction,
}: Props) {
  const [draft, setDraft] = useState("");
  const [editing, setEditing] = useState<{ from: string; value: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, startBusy] = useTransition();

  function run(action: () => Promise<Result>, done?: () => void) {
    if (busy) return;
    setError(null);
    startBusy(async () => {
      const r = await action();
      if (!r.ok) return setError(r.error);
      done?.();
    });
  }

  const inputProps = {
    className: `${styles.input} ${local.mono}`,
    maxLength,
    disabled: busy,
    autoCapitalize: "none",
    autoCorrect: "off",
    autoComplete: "off",
    spellCheck: false,
  };

  return (
    <div>
      <form
        className={local.addRow}
        onSubmit={(e) => {
          e.preventDefault();
          run(() => addAction(draft), () => setDraft(""));
        }}
      >
        <input
          {...inputProps}
          placeholder="e.g. npm run db:seed"
          aria-label="New approved command"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
        />
        <button type="submit" className={styles.btn} disabled={busy || !draft.trim()}>
          Add command
        </button>
      </form>

      {error && (
        <div className={styles.error} role="alert" style={{ marginBottom: 10 }}>
          {error}
        </div>
      )}

      {commands.length === 0 ? (
        <div className={styles.muted} style={{ fontSize: 13 }}>
          No approved commands, so AI agents cannot run any.
        </div>
      ) : (
        <ul className={local.list}>
          {commands.map((c) =>
            editing?.from === c ? (
              <li key={c}>
                <form
                  className={`${local.row} ${local.editing}`}
                  onSubmit={(e) => {
                    e.preventDefault();
                    run(() => editAction(c, editing.value), () => setEditing(null));
                  }}
                >
                  <input
                    {...inputProps}
                    autoFocus
                    aria-label={`Edit ${c}`}
                    value={editing.value}
                    onChange={(e) => setEditing({ from: c, value: e.target.value })}
                    onKeyDown={(e) => {
                      if (e.key === "Escape") setEditing(null);
                    }}
                  />
                  <button type="submit" className={styles.btn} disabled={busy || !editing.value.trim()}>
                    Save
                  </button>
                  <button type="button" className={styles.btnGhost} onClick={() => setEditing(null)} disabled={busy}>
                    Cancel
                  </button>
                </form>
              </li>
            ) : (
              <li key={c} className={local.row}>
                <span className={local.command}>{c}</span>
                <button
                  type="button"
                  className={styles.btnGhost}
                  aria-label={`Edit ${c}`}
                  disabled={busy}
                  onClick={() => {
                    setError(null);
                    setEditing({ from: c, value: c });
                  }}
                >
                  Edit
                </button>
                <button
                  type="button"
                  className={styles.btnDanger}
                  aria-label={`Remove ${c}`}
                  disabled={busy}
                  onClick={() => run(() => removeAction(c))}
                >
                  Remove
                </button>
              </li>
            ),
          )}
        </ul>
      )}

      <div className={local.foot}>
        <span>
          {commands.length} approved command{commands.length === 1 ? "" : "s"}
        </span>
        {!isDefault && (
          <button
            type="button"
            className={styles.btnGhost}
            disabled={busy}
            onClick={() => {
              if (!window.confirm("Replace the whole list with the default commands?")) return;
              run(resetAction, () => setEditing(null));
            }}
          >
            Reset to defaults
          </button>
        )}
      </div>
    </div>
  );
}
