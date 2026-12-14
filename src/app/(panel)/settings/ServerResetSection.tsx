"use client";

import { useMemo, useState, useTransition } from "react";
import TaskProgress from "@/components/TaskProgress/TaskProgress";
import styles from "@/components/page.module.css";
import local from "./serverReset.module.css";
import {
  selectionCount,
  type ResetFlagKey,
  type ResetGroup,
  type ResetInventory,
  type ResetListKey,
  type ResetSelection,
} from "@/lib/serverReset";
import type { InventoryResult, StartResetResult } from "@/server-actions/serverReset";

type Props = {
  loadAction: () => Promise<InventoryResult>;
  startAction: (input: {
    selection: ResetSelection;
    password: string;
    totp: string;
    phrase: string;
    acknowledged: boolean;
  }) => Promise<StartResetResult>;
};

type Stage = "closed" | "choose" | "review" | "confirm" | "running";

const EMPTY: ResetSelection = { lists: {}, flags: {}, appsWipeData: true };

export default function ServerResetSection({ loadAction, startAction }: Props) {
  const [stage, setStage] = useState<Stage>("closed");
  const [inventory, setInventory] = useState<ResetInventory | null>(null);
  const [sel, setSel] = useState<ResetSelection>(EMPTY);
  const [error, setError] = useState<string | null>(null);
  const [acknowledged, setAcknowledged] = useState(false);
  const [phrase, setPhrase] = useState("");
  const [password, setPassword] = useState("");
  const [totp, setTotp] = useState("");
  const [taskId, setTaskId] = useState<string | null>(null);
  const [done, setDone] = useState<"succeeded" | "failed" | null>(null);
  const [pending, start] = useTransition();

  const count = selectionCount(sel);

  const load = () => {
    setError(null);
    start(async () => {
      const r = await loadAction();
      if (!r.ok) {
        setError(r.error);
        return;
      }
      setInventory(r.inventory);
      setSel(EMPTY);
      setAcknowledged(false);
      setStage("choose");
    });
  };

  const cancel = () => {
    setStage("closed");
    setInventory(null);
    setSel(EMPTY);
    setError(null);
    setAcknowledged(false);
    setPhrase("");
    setPassword("");
    setTotp("");
  };

  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    if (!inventory || pending) return;
    setError(null);
    start(async () => {
      const r = await startAction({ selection: sel, password, totp, phrase, acknowledged });
      if (!r.ok) {
        setError(r.error);
        return;
      }
      setPassword("");
      setTotp("");
      setTaskId(r.taskId);
      setDone(null);
      setStage("running");
    });
  };

  if (stage === "closed") {
    return (
      <>
        <p className={styles.muted} style={{ marginBottom: 10 }}>
          Wipe this server back towards a clean state: choose exactly which apps, domains, mail, databases, SSH
          keys, users, one-click installs, backups and files to delete. Nothing is removed until you review the
          list, confirm it twice and enter your password.
        </p>
        {error && <div className={styles.error}>{error}</div>}
        <button type="button" className={styles.btnDanger} onClick={load} disabled={pending} aria-busy={pending}>
          {pending ? "Reading the server..." : "Choose what to wipe..."}
        </button>
      </>
    );
  }

  if (!inventory) return null;

  if (stage === "running" && taskId) {
    return (
      <>
        <TaskProgress key={taskId} taskId={taskId} onComplete={(s) => setDone(s)} />
        {done && (
          <div className={local.footer}>
            <span className={styles.muted}>
              {done === "succeeded"
                ? "Reset finished."
                : "Reset finished with errors. Lines marked FAILED were left in place."}
            </span>
            <button type="button" className={styles.btnGhost} onClick={cancel}>
              Close
            </button>
          </div>
        )}
      </>
    );
  }

  if (stage === "choose") {
    return (
      <Chooser
        inventory={inventory}
        sel={sel}
        setSel={setSel}
        count={count}
        onCancel={cancel}
        onNext={() => {
          setError(null);
          setStage("review");
        }}
      />
    );
  }

  if (stage === "review") {
    return (
      <div>
        <div className={local.danger}>
          <strong>Step 1 of 2: review.</strong> These {count} item(s) will be permanently deleted. There is no undo,
          and the panel takes no backup first.
        </div>
        <Summary inventory={inventory} sel={sel} />
        <label className={local.ack}>
          <input type="checkbox" checked={acknowledged} onChange={(e) => setAcknowledged(e.target.checked)} />
          <span>I understand that everything listed above is deleted for good.</span>
        </label>
        <div className={local.footer}>
          <button type="button" className={styles.btnGhost} onClick={() => setStage("choose")}>
            Back
          </button>
          <button
            type="button"
            className={styles.btnDanger}
            disabled={!acknowledged}
            onClick={() => {
              setPhrase("");
              setError(null);
              setStage("confirm");
            }}
          >
            Continue
          </button>
        </div>
      </div>
    );
  }

  const ready =
    acknowledged && phrase.trim() === inventory.confirmPhrase && password.length > 0 && (!inventory.totpRequired || totp.trim().length >= 6);

  return (
    <form onSubmit={submit} autoComplete="off">
      <div className={local.danger}>
        <strong>Step 2 of 2: confirm.</strong> You are about to delete {count} item(s) from this server.
      </div>
      <label className={local.field}>
        <span>
          Type <code className={styles.code}>{inventory.confirmPhrase}</code> to confirm
        </span>
        <input
          className={styles.input}
          value={phrase}
          onChange={(e) => setPhrase(e.target.value)}
          autoComplete="off"
          autoCorrect="off"
          autoCapitalize="off"
          spellCheck={false}
          aria-label={`Type ${inventory.confirmPhrase} to confirm`}
        />
      </label>
      <label className={local.field}>
        <span>Your panel password</span>
        <input
          className={styles.input}
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="current-password"
        />
      </label>
      {inventory.totpRequired && (
        <label className={local.field}>
          <span>Two-factor code</span>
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
      <div className={local.footer}>
        <button type="button" className={styles.btnGhost} onClick={() => setStage("review")} disabled={pending}>
          Back
        </button>
        <button type="button" className={styles.btnGhost} onClick={cancel} disabled={pending}>
          Cancel
        </button>
        <button type="submit" className={styles.btnDanger} disabled={!ready || pending} aria-busy={pending}>
          {pending ? "Starting..." : `Wipe ${count} item(s)`}
        </button>
      </div>
    </form>
  );
}

function Chooser({
  inventory,
  sel,
  setSel,
  count,
  onCancel,
  onNext,
}: {
  inventory: ResetInventory;
  sel: ResetSelection;
  setSel: (s: ResetSelection) => void;
  count: number;
  onCancel: () => void;
  onNext: () => void;
}) {
  const setList = (key: ResetListKey, ids: string[]) => setSel({ ...sel, lists: { ...sel.lists, [key]: ids } });
  const setFlag = (key: ResetFlagKey, on: boolean) => setSel({ ...sel, flags: { ...sel.flags, [key]: on } });

  const selectAll = () => {
    const lists: ResetSelection["lists"] = {};
    for (const g of inventory.groups) lists[g.key] = g.items.map((i) => i.id);
    const flags: ResetSelection["flags"] = {};
    for (const f of inventory.flags) flags[f.key] = true;
    setSel({ lists, flags, appsWipeData: true });
  };

  return (
    <div>
      <div className={local.toolbar}>
        <button type="button" className={styles.btnGhost} onClick={selectAll}>
          Select everything
        </button>
        <button type="button" className={styles.btnGhost} onClick={() => setSel(EMPTY)}>
          Clear
        </button>
      </div>
      <div className={local.groups}>
        {inventory.groups.map((g) => (
          <GroupBox key={g.key} group={g} chosen={sel.lists[g.key] ?? []} onChange={(ids) => setList(g.key, ids)}>
            {g.key === "apps" && g.items.length > 0 && (
              <label className={local.option}>
                <input
                  type="checkbox"
                  checked={sel.appsWipeData}
                  onChange={(e) => setSel({ ...sel, appsWipeData: e.target.checked })}
                />
                <span>Also delete the apps&apos; source folders and data</span>
              </label>
            )}
          </GroupBox>
        ))}
        <fieldset className={local.group}>
          <legend className={local.legend}>Files and storage</legend>
          {inventory.flags.map((f) => (
            <label key={f.key} className={local.item}>
              <input type="checkbox" checked={!!sel.flags[f.key]} onChange={(e) => setFlag(f.key, e.target.checked)} />
              <span>
                <span className={local.itemLabel}>{f.title}</span>
                <span className={local.itemDetail}>{f.hint}</span>
              </span>
            </label>
          ))}
        </fieldset>
      </div>
      {inventory.notOffered.length > 0 && (
        <p className={`${styles.muted} ${local.small}`}>
          Not offered: {inventory.notOffered.join(" ")} The panel itself, its database and its admin account are never
          touched.
        </p>
      )}
      <div className={`${local.footer} ${local.sticky}`}>
        <span className={styles.muted}>{count} selected</span>
        <button type="button" className={styles.btnGhost} onClick={onCancel}>
          Cancel
        </button>
        <button type="button" className={styles.btnDanger} disabled={count === 0} onClick={onNext}>
          Review {count > 0 ? `${count} item(s)` : ""}
        </button>
      </div>
    </div>
  );
}

function GroupBox({
  group,
  chosen,
  onChange,
  children,
}: {
  group: ResetGroup;
  chosen: string[];
  onChange: (ids: string[]) => void;
  children?: React.ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const chosenSet = useMemo(() => new Set(chosen), [chosen]);
  const all = group.items.length > 0 && group.items.every((i) => chosenSet.has(i.id));
  const some = chosen.length > 0 && !all;

  const toggle = (id: string, on: boolean) => {
    const next = new Set(chosenSet);
    if (on) next.add(id);
    else next.delete(id);
    onChange(group.items.map((i) => i.id).filter((x) => next.has(x)));
  };

  return (
    <fieldset className={local.group}>
      <legend className={local.legend}>{group.title}</legend>
      {group.error ? (
        <div className={`${styles.muted} ${local.small}`}>Could not read: {group.error}</div>
      ) : group.items.length === 0 ? (
        <div className={`${styles.muted} ${local.small}`}>Nothing here.</div>
      ) : (
        <>
          <div className={local.groupHead}>
            <label className={local.option}>
              <input
                type="checkbox"
                checked={all}
                ref={(el) => {
                  if (el) el.indeterminate = some;
                }}
                onChange={(e) => onChange(e.target.checked ? group.items.map((i) => i.id) : [])}
              />
              <span>
                All {group.items.length}
                {chosen.length > 0 && !all ? ` (${chosen.length} chosen)` : ""}
              </span>
            </label>
            <button type="button" className={local.linkBtn} onClick={() => setOpen(!open)} aria-expanded={open}>
              {open ? "Hide list" : "Pick items"}
            </button>
          </div>
          {group.hint && <div className={`${styles.muted} ${local.small}`}>{group.hint}</div>}
          {children}
          {open && (
            <div className={local.items}>
              {group.items.map((i) => (
                <label key={i.id} className={local.item}>
                  <input type="checkbox" checked={chosenSet.has(i.id)} onChange={(e) => toggle(i.id, e.target.checked)} />
                  <span>
                    <span className={local.itemLabel}>{i.label}</span>
                    {i.detail && <span className={local.itemDetail}>{i.detail}</span>}
                    {i.warn && <span className={local.itemWarn}>{i.warn}</span>}
                  </span>
                </label>
              ))}
            </div>
          )}
        </>
      )}
    </fieldset>
  );
}

function Summary({ inventory, sel }: { inventory: ResetInventory; sel: ResetSelection }) {
  return (
    <ul className={local.summary}>
      {inventory.groups.map((g) => {
        const ids = new Set(sel.lists[g.key] ?? []);
        const items = g.items.filter((i) => ids.has(i.id));
        if (items.length === 0) return null;
        const warns = items.filter((i) => i.warn);
        return (
          <li key={g.key}>
            <strong>
              {g.title} ({items.length})
            </strong>
            {g.key === "apps" && <span className={styles.muted}>{sel.appsWipeData ? ", with their data" : ", data kept"}</span>}
            <div className={local.names}>{items.map((i) => i.label).join(", ")}</div>
            {warns.map((w) => (
              <div key={w.id} className={local.itemWarn}>
                {w.label}: {w.warn}
              </div>
            ))}
          </li>
        );
      })}
      {inventory.flags
        .filter((f) => sel.flags[f.key])
        .map((f) => (
          <li key={f.key}>
            <strong>{f.title}</strong>
            <div className={local.names}>{f.hint}</div>
          </li>
        ))}
    </ul>
  );
}
