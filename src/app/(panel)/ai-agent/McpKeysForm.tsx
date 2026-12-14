"use client";

import { useMemo, useState, useTransition } from "react";
import { copyText } from "@/lib/clipboard";
import styles from "@/components/page.module.css";
import local from "./McpKeys.module.css";
import type { McpKey, McpScope } from "@/lib/mcpToken";
import type { GenerateResult } from "@/server-actions/mcpToken";

type Result = { ok: true } | { ok: false; error: string };

export type KeyTool = { name: string; description: string; readOnly: boolean };
export type KeyToolGroup = { page: string; tools: KeyTool[] };

type Patch = { name?: string; scope?: McpScope; disabledTools?: string[] };

type Props = {
  keys: McpKey[];
  groups: KeyToolGroup[];
  envFallbackAvailable: boolean;
  maxNameLength: number;
  createAction: (name: string, scope: McpScope) => Promise<GenerateResult>;
  regenerateAction: (id: number) => Promise<GenerateResult>;
  updateAction: (id: number, patch: Patch) => Promise<Result>;
  deleteAction: (id: number) => Promise<Result>;
};

function ScopeToggle({
  value,
  onChange,
  disabled,
}: {
  value: McpScope;
  onChange: (s: McpScope) => void;
  disabled?: boolean;
}) {
  return (
    <span className={local.segment} role="group" aria-label="Access level">
      <button type="button" aria-pressed={value === "full"} onClick={() => onChange("full")} disabled={disabled}>
        Full access
      </button>
      <button type="button" aria-pressed={value === "read"} onClick={() => onChange("read")} disabled={disabled}>
        Read-only
      </button>
    </span>
  );
}

function day(iso: string | null): string | null {
  return iso ? iso.slice(0, 10) : null;
}

function lastUsed(iso: string | null): string {
  if (!iso) return "never used";
  const ms = Date.now() - Date.parse(iso);
  if (!Number.isFinite(ms)) return "never used";
  const min = Math.floor(ms / 60_000);
  if (min < 1) return "used just now";
  if (min < 60) return `used ${min} min ago`;
  const h = Math.floor(min / 60);
  if (h < 48) return `used ${h} h ago`;
  return `used ${day(iso)}`;
}

export default function McpKeysForm({
  keys,
  groups,
  envFallbackAvailable,
  maxNameLength,
  createAction,
  regenerateAction,
  updateAction,
  deleteAction,
}: Props) {
  const [newName, setNewName] = useState("");
  const [newScope, setNewScope] = useState<McpScope>("full");
  const [fresh, setFresh] = useState<{ name: string; token: string } | null>(null);
  const [copied, setCopied] = useState(false);
  const [editing, setEditing] = useState<number | null>(null);
  const [busy, startBusy] = useTransition();
  const [error, setError] = useState<string | null>(null);

  const allTools = useMemo(() => groups.flatMap((g) => g.tools), [groups]);

  const run = (fn: () => Promise<void>) => {
    if (busy) return;
    setError(null);
    startBusy(fn);
  };

  function create() {
    const name = newName.trim();
    if (!name) {
      setError("Give the key a name, for example the AI client that will use it.");
      return;
    }
    run(async () => {
      const r = await createAction(name, newScope);
      if (!r.ok) return setError(r.error);
      setFresh({ name, token: r.token });
      setCopied(false);
      setNewName("");
    });
  }

  function copy() {
    if (!fresh) return;
    void copyText(fresh.token).then((ok) => {
      if (ok) setCopied(true);
    });
  }

  return (
    <div>
      {envFallbackAvailable && keys.length === 0 && (
        <div className={styles.notice} style={{ marginBottom: 12 }}>
          Using <span className={styles.code}>MCP_TOKEN</span> from{" "}
          <span className={styles.code}>/etc/vps-panel/.env</span> (full access, every tool). Create a key
          here to replace it with one you can name and limit.
        </div>
      )}

      <div className={local.newRow}>
        <input
          className={styles.input}
          placeholder="New key name, e.g. Claude Desktop"
          value={newName}
          maxLength={maxNameLength}
          onChange={(e) => setNewName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              create();
            }
          }}
          disabled={busy}
          aria-label="New key name"
        />
        <ScopeToggle value={newScope} onChange={setNewScope} disabled={busy} />
        <button type="button" className={styles.btn} onClick={create} disabled={busy}>
          {busy ? "..." : "Create key"}
        </button>
      </div>

      {fresh && (
        <div className={styles.notice} style={{ marginBottom: 12 }}>
          <div style={{ marginBottom: 6 }}>
            Copy the token for <strong>{fresh.name}</strong> now. Only a hash of it is stored, so it cannot be
            shown again.
          </div>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            <input
              readOnly
              value={fresh.token}
              className={styles.input}
              style={{ flex: "1 1 260px", minWidth: 0, fontFamily: "var(--mono)", fontSize: 12 }}
              onFocus={(e) => e.target.select()}
            />
            <button type="button" className={styles.btnGhost} onClick={copy}>
              {copied ? "Copied!" : "Copy"}
            </button>
            <button type="button" className={styles.btnGhost} onClick={() => setFresh(null)}>
              Done
            </button>
          </div>
        </div>
      )}

      {error && <div className={styles.error} style={{ marginBottom: 10 }}>{error}</div>}

      {keys.length === 0 ? (
        <div className={styles.muted} style={{ fontSize: 13 }}>
          No keys yet{envFallbackAvailable ? "" : ", so MCP is off"}.
        </div>
      ) : (
        <div className={local.list}>
          {keys.map((k) => (
            <KeyCard
              key={k.id}
              k={k}
              groups={groups}
              allTools={allTools}
              open={editing === k.id}
              busy={busy}
              maxNameLength={maxNameLength}
              onToggle={() => setEditing(editing === k.id ? null : k.id)}
              onSave={(patch) =>
                run(async () => {
                  const r = await updateAction(k.id, patch);
                  if (!r.ok) return setError(r.error);
                  setEditing(null);
                })
              }
              onRegenerate={() => {
                if (
                  !window.confirm(
                    `Make a new token for "${k.name}"? Clients using the old one stop working until you paste the new one.`,
                  )
                ) {
                  return;
                }
                run(async () => {
                  const r = await regenerateAction(k.id);
                  if (!r.ok) return setError(r.error);
                  setFresh({ name: k.name, token: r.token });
                  setCopied(false);
                });
              }}
              onDelete={() => {
                const last = keys.length === 1;
                const tail = last
                  ? envFallbackAvailable
                    ? " MCP_TOKEN from .env takes over."
                    : " It is the last key, so MCP turns off."
                  : "";
                if (!window.confirm(`Delete "${k.name}"? Clients using it stop working.${tail}`)) return;
                run(async () => {
                  const r = await deleteAction(k.id);
                  if (!r.ok) return setError(r.error);
                  if (editing === k.id) setEditing(null);
                });
              }}
            />
          ))}
        </div>
      )}
    </div>
  );
}

function KeyCard({
  k,
  groups,
  allTools,
  open,
  busy,
  maxNameLength,
  onToggle,
  onSave,
  onRegenerate,
  onDelete,
}: {
  k: McpKey;
  groups: KeyToolGroup[];
  allTools: KeyTool[];
  open: boolean;
  busy: boolean;
  maxNameLength: number;
  onToggle: () => void;
  onSave: (patch: Patch) => void;
  onRegenerate: () => void;
  onDelete: () => void;
}) {
  const known = new Set(allTools.map((t) => t.name));
  const disabledNow = k.disabledTools.filter((t) => known.has(t));
  const available = (t: KeyTool, scope: McpScope) => scope === "full" || t.readOnly;
  const onCount = allTools.filter((t) => available(t, k.scope) && !disabledNow.includes(t.name)).length;
  const reach = allTools.filter((t) => available(t, k.scope)).length;

  return (
    <div className={local.card}>
      <div className={local.cardHead}>
        <span className={local.keyName}>{k.name}</span>
        <span className={`${local.tag} ${k.scope === "full" ? local.tagFull : ""}`}>
          {k.scope === "full" ? "Full access" : "Read-only"}
        </span>
        <span className={local.meta}>
          {onCount === reach ? `all ${reach} tools on` : `${onCount} of ${reach} tools on`} · ending in{" "}
          <span className={styles.code}>{k.hint}</span>
          {day(k.createdAt) && <> · created {day(k.createdAt)}</>} · {lastUsed(k.lastUsedAt)}
        </span>
        <button type="button" className={styles.btnGhost} onClick={onToggle} disabled={busy} aria-expanded={open}>
          {open ? "Close" : "Edit"}
        </button>
      </div>
      {open && (
        <KeyEditor
          k={k}
          groups={groups}
          busy={busy}
          maxNameLength={maxNameLength}
          initialDisabled={disabledNow}
          onCancel={onToggle}
          onSave={onSave}
          onRegenerate={onRegenerate}
          onDelete={onDelete}
        />
      )}
    </div>
  );
}

function KeyEditor({
  k,
  groups,
  busy,
  maxNameLength,
  initialDisabled,
  onCancel,
  onSave,
  onRegenerate,
  onDelete,
}: {
  k: McpKey;
  groups: KeyToolGroup[];
  busy: boolean;
  maxNameLength: number;
  initialDisabled: string[];
  onCancel: () => void;
  onSave: (patch: Patch) => void;
  onRegenerate: () => void;
  onDelete: () => void;
}) {
  const [name, setName] = useState(k.name);
  const [scope, setScope] = useState<McpScope>(k.scope);
  const [disabled, setDisabled] = useState<Set<string>>(() => new Set(initialDisabled));

  const locked = (t: KeyTool) => scope === "read" && !t.readOnly;
  const isOn = (t: KeyTool) => !locked(t) && !disabled.has(t.name);

  function setMany(names: string[], on: boolean) {
    setDisabled((prev) => {
      const next = new Set(prev);
      for (const n of names) {
        if (on) next.delete(n);
        else next.add(n);
      }
      return next;
    });
  }

  const usable = groups.flatMap((g) => g.tools).filter((t) => !locked(t));
  const onTotal = usable.filter(isOn).length;

  const dirty =
    name.trim() !== k.name ||
    scope !== k.scope ||
    disabled.size !== initialDisabled.length ||
    initialDisabled.some((t) => !disabled.has(t));

  function save() {
    const patch: Patch = {};
    if (name.trim() !== k.name) patch.name = name;
    if (scope !== k.scope) patch.scope = scope;
    patch.disabledTools = Array.from(disabled);
    onSave(patch);
  }

  return (
    <div className={local.edit}>
      <label className={local.field}>
        Name
        <input
          className={styles.input}
          value={name}
          maxLength={maxNameLength}
          onChange={(e) => setName(e.target.value)}
          disabled={busy}
        />
      </label>

      <div className={local.field}>
        Access level
        <div>
          <ScopeToggle value={scope} onChange={setScope} disabled={busy} />
        </div>
        {scope === "read" && (
          <span>Read-only keys can never call tools that change something, so those stay off.</span>
        )}
      </div>

      <div className={local.field}>
        <div className={local.toolsHead}>
          <span>
            Tools: {onTotal} of {usable.length} on
          </span>
          <span className={local.spacer} />
          <button
            type="button"
            className={local.miniBtn}
            onClick={() => setMany(usable.map((t) => t.name), true)}
            disabled={busy}
          >
            All on
          </button>
          <button
            type="button"
            className={local.miniBtn}
            onClick={() => setMany(usable.map((t) => t.name), false)}
            disabled={busy}
          >
            All off
          </button>
        </div>
        <div>
          {groups.map((g) => {
            const groupUsable = g.tools.filter((t) => !locked(t));
            const groupOn = groupUsable.filter(isOn).length;
            const allOn = groupUsable.length > 0 && groupOn === groupUsable.length;
            return (
              <details key={g.page} className={local.group}>
                <summary>
                  <span>{g.page}</span>
                  <span className={local.groupCount}>
                    {groupOn}/{g.tools.length} on
                  </span>
                  <button
                    type="button"
                    className={local.miniBtn}
                    disabled={busy || groupUsable.length === 0}
                    onClick={(e) => {
                      e.preventDefault();
                      setMany(groupUsable.map((t) => t.name), !allOn);
                    }}
                  >
                    {allOn ? "All off" : "All on"}
                  </button>
                </summary>
                {g.tools.map((t) => {
                  const lock = locked(t);
                  const on = isOn(t);
                  return (
                    <label
                      key={t.name}
                      className={local.toolRow}
                      data-locked={lock}
                      title={lock ? "Needs a full-access key" : t.description}
                    >
                      <span className={local.toolText}>
                        <span className={local.toolName}>{t.name}</span>
                        <span className={local.toolDesc}>
                          {lock ? "Needs full access" : t.description}
                        </span>
                      </span>
                      <input
                        type="checkbox"
                        role="switch"
                        className={local.srOnly}
                        checked={on}
                        disabled={busy || lock}
                        onChange={(e) => setMany([t.name], e.target.checked)}
                        aria-label={t.name}
                      />
                      <span className={local.switch} data-on={on} aria-hidden="true" />
                    </label>
                  );
                })}
              </details>
            );
          })}
        </div>
      </div>

      <div className={local.buttons}>
        <button type="button" className={styles.btn} onClick={save} disabled={busy || !dirty}>
          {busy ? "..." : "Save"}
        </button>
        <button type="button" className={styles.btnGhost} onClick={onCancel} disabled={busy}>
          Cancel
        </button>
        <span style={{ flex: 1 }} />
        <button type="button" className={styles.btnGhost} onClick={onRegenerate} disabled={busy}>
          New token
        </button>
        <button type="button" className={styles.btnDanger} onClick={onDelete} disabled={busy}>
          Delete
        </button>
      </div>
    </div>
  );
}
