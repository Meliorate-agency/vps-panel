"use client";

import { useEffect, useRef, useState, useTransition } from "react";
import { createPortal } from "react-dom";
import ConfirmDialog from "@/components/ConfirmDialog/ConfirmDialog";
import { copyText } from "@/lib/clipboard";
import styles from "@/components/page.module.css";

type FetchKeyResult =
  | { ok: true; content: string }
  | { ok: false; error: string };

type SaveResult =
  | { ok: true; fingerprint?: string | null }
  | { ok: false; error: string; needsForce?: boolean };

type ModalKind =
  | { kind: "none" }
  | {
      kind: "viewKeypair";
      loading: boolean;
      publicKey?: string;
      publicError?: string;
      privateKey?: string;
      privateError?: string;
    }
  | { kind: "confirmDelete" };

type MenuPosition = { right: number; top?: number; bottom?: number };

const MENU_ROOM_PX = 110;

function menuPosition(button: HTMLElement): MenuPosition {
  const rect = button.getBoundingClientRect();
  const right = Math.max(8, document.documentElement.clientWidth - rect.right);
  return window.innerHeight - rect.bottom < MENU_ROOM_PX
    ? { right, bottom: window.innerHeight - rect.top + 4 }
    : { right, top: rect.bottom + 4 };
}

export default function KeyActionsMenu({
  user,
  fingerprint,
  keyType,
  comment,
  keypairName,
  authorized,
  fetchPublic,
  fetchPrivate,
  savePublic,
  savePrivate,
  deleteAction,
}: {
  user: string;
  fingerprint: string;
  keyType: string;
  comment: string;
  keypairName: string | null;
  authorized: boolean;
  fetchPublic: (user: string, fp: string) => Promise<FetchKeyResult>;
  fetchPrivate: (user: string, name: string) => Promise<FetchKeyResult>;
  savePublic: (user: string, fp: string, content: string, force?: boolean) => Promise<SaveResult>;
  savePrivate: (user: string, name: string, content: string) => Promise<SaveResult>;
  deleteAction: (
    user: string,
    fp: string,
    purgeKeypair?: string,
    force?: boolean,
  ) => Promise<{ ok: true } | { ok: false; error: string; needsForce?: boolean }>;
}) {
  const [menuPos, setMenuPos] = useState<MenuPosition | null>(null);
  const menuOpen = menuPos !== null;
  const [modal, setModal] = useState<ModalKind>({ kind: "none" });
  const [deletePending, startDelete] = useTransition();
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [deleteAnyway, setDeleteAnyway] = useState(false);
  const [purgeFiles, setPurgeFiles] = useState(false);
  const [copiedField, setCopiedField] = useState<"public" | "private" | null>(
    null,
  );
  const buttonRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!menuOpen) return;
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (buttonRef.current?.contains(target) || menuRef.current?.contains(target)) return;
      setMenuPos(null);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMenuPos(null);
    };
    const onMove = () => setMenuPos(null);
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    window.addEventListener("scroll", onMove, true);
    window.addEventListener("resize", onMove);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", onMove, true);
      window.removeEventListener("resize", onMove);
    };
  }, [menuOpen]);

  const [currentFp, setCurrentFp] = useState(fingerprint);
  useEffect(() => {
    setCurrentFp(fingerprint);
  }, [fingerprint]);

  const onViewKeypair = async () => {
    setMenuPos(null);
    setCopiedField(null);
    setModal({ kind: "viewKeypair", loading: true });
    const [pubResp, privResp] = await Promise.all([
      fetchPublic(user, currentFp),
      keypairName
        ? fetchPrivate(user, keypairName)
        : Promise.resolve<FetchKeyResult>({
            ok: false,
            error:
              "No private key on disk for this row — only the public half was imported.",
          }),
    ]);
    setModal({
      kind: "viewKeypair",
      loading: false,
      publicKey: pubResp.ok ? pubResp.content : undefined,
      publicError: pubResp.ok ? undefined : pubResp.error,
      privateKey: privResp.ok ? privResp.content : undefined,
      privateError: privResp.ok ? undefined : privResp.error,
    });
  };

  const onAskDelete = () => {
    setMenuPos(null);
    setDeleteError(null);
    setDeleteAnyway(false);
    setPurgeFiles(false);
    setModal({ kind: "confirmDelete" });
  };

  const onConfirmDelete = () => {
    setDeleteError(null);
    startDelete(async () => {
      try {
        const res = await deleteAction(
          user,
          fingerprint,
          keypairName && (purgeFiles || !authorized) ? keypairName : undefined,
          deleteAnyway,
        );
        if (!res.ok) {
          setDeleteError(res.error);
          setDeleteAnyway(res.needsForce === true);
          return;
        }
        setModal({ kind: "none" });
      } catch (e) {
        setDeleteError(e instanceof Error ? e.message : String(e));
      }
    });
  };

  const closeModal = () => {
    if (deletePending) return;
    setModal({ kind: "none" });
    setCopiedField(null);
  };

  const copyToClipboard = async (text: string, which: "public" | "private") => {
    if (!(await copyText(text))) return;
    setCopiedField(which);
    setTimeout(() => setCopiedField(null), 1500);
  };

  return (
    <div style={{ display: "inline-block" }}>
      <button
        ref={buttonRef}
        type="button"
        aria-label="Key actions"
        aria-haspopup="menu"
        aria-expanded={menuOpen}
        onClick={(e) => setMenuPos(menuOpen ? null : menuPosition(e.currentTarget))}
        style={{
          background: "transparent",
          border: 0,
          padding: "4px 10px",
          cursor: "pointer",
          color: "var(--text)",
          fontSize: 18,
          lineHeight: 1,
          borderRadius: 4,
          letterSpacing: 2,
        }}
        title="Actions"
      >
        ⋯
      </button>
      {menuPos &&
        createPortal(
          <div
            ref={menuRef}
            role="menu"
            style={{
              position: "fixed",
              ...menuPos,
              background: "var(--bg-elev)",
              border: "1px solid var(--border)",
              borderRadius: 6,
              boxShadow: "0 8px 24px rgba(0,0,0,0.4)",
              zIndex: 50,
              minWidth: 160,
              padding: 4,
              display: "flex",
              flexDirection: "column",
            }}
          >
            <MenuItem onClick={onViewKeypair}>View keypair</MenuItem>
            <div
              style={{
                height: 1,
                background: "var(--border)",
                margin: "4px 0",
              }}
            />
            <MenuItem onClick={onAskDelete} danger>
              Delete
            </MenuItem>
          </div>,
          document.body,
        )}

      <ConfirmDialog
        open={modal.kind === "viewKeypair"}
        title="Keypair"
        hideActions
        lockDismiss
        onConfirm={closeModal}
        onCancel={closeModal}
      >
        {modal.kind === "viewKeypair" && (
          <KeypairView
            loading={modal.loading}
            user={user}
            keyType={keyType}
            comment={comment}
            publicKey={modal.publicKey}
            publicError={modal.publicError}
            privateKey={modal.privateKey}
            privateError={modal.privateError}
            copiedField={copiedField}
            onCopy={copyToClipboard}
            onClose={closeModal}
            onSavePublic={
              authorized
                ? async (content, force) => {
                    const r = await savePublic(user, currentFp, content, force);
                    if (r.ok && r.fingerprint) {
                      setCurrentFp(r.fingerprint);
                    }
                    return r;
                  }
                : null
            }
            onSavePrivate={
              keypairName
                ? async (content) => savePrivate(user, keypairName, content)
                : null
            }
          />
        )}
      </ConfirmDialog>

      <ConfirmDialog
        open={modal.kind === "confirmDelete"}
        title={authorized ? "Remove SSH key?" : "Delete keypair?"}
        confirmLabel={deleteAnyway ? "Remove anyway" : authorized ? "Remove key" : "Delete keypair"}
        cancelLabel={authorized ? "Keep key" : "Keep keypair"}
        tone="danger"
        pending={deletePending}
        onConfirm={onConfirmDelete}
        onCancel={closeModal}
      >
        {authorized ? (
          <p style={{ marginTop: 0 }}>
            This deletes the public key from{" "}
            <span className={styles.code}>
              {user === "root"
                ? "/root/.ssh/authorized_keys"
                : `~${user}/.ssh/authorized_keys`}
            </span>
            . Sessions already authenticated with it stay connected, but new
            SSH attempts using this key will be refused.
          </p>
        ) : (
          <p style={{ marginTop: 0 }}>
            This deletes <span className={styles.code}>~/.ssh/{keypairName}</span> and its{" "}
            <span className={styles.code}>.pub</span>, and the matching{" "}
            <span className={styles.code}>Host</span> block in{" "}
            <span className={styles.code}>~/.ssh/config</span> if there is one. The key
            can&apos;t log in here; the server uses it to reach other hosts, so whatever uses
            it stops working. For a GitHub deploy key, pulls from that repository fail.
          </p>
        )}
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
            <strong>User:</strong> {user}
          </div>
          <div>
            <strong>Type:</strong> {keyType || "—"}
          </div>
          <div>
            <strong>Fingerprint:</strong> {fingerprint}
          </div>
          {comment && (
            <div>
              <strong>Comment:</strong> {comment}
            </div>
          )}
        </div>
        {keypairName && authorized && (
          <div
            style={{
              marginTop: 10,
              padding: "8px 10px",
              background: "rgba(255, 196, 0, 0.08)",
              border: "1px solid rgba(255, 196, 0, 0.28)",
              borderRadius: 6,
              fontSize: 12,
            }}
          >
            <label
              style={{
                display: "flex",
                alignItems: "flex-start",
                gap: 8,
                cursor: "pointer",
              }}
            >
              <input
                type="checkbox"
                checked={purgeFiles}
                onChange={(e) => setPurgeFiles(e.target.checked)}
                disabled={deletePending}
                style={{ marginTop: 2, flexShrink: 0 }}
              />
              <span>
                Also delete the keypair files{" "}
                <span className={styles.code}>~/.ssh/{keypairName}</span> +{" "}
                <span className={styles.code}>.pub</span> and the matching{" "}
                <span className={styles.code}>Host</span> block in{" "}
                <span className={styles.code}>~/.ssh/config</span>.
              </span>
            </label>
            <p style={{ margin: "8px 0 0", opacity: 0.85 }}>
              {purgeFiles
                ? "The private key is deleted for good - outbound git/SSH using this keypair will stop working. The name becomes free to re-create (as a brand-new key)."
                : "Left unchecked, the files stay on disk so outbound git operations keep working - but the name stays taken: generating a new keypair with this name will fail until the files are deleted."}
            </p>
          </div>
        )}
        {deleteError && (
          <div className={styles.error} style={{ marginTop: 10 }}>
            {deleteError}
          </div>
        )}
      </ConfirmDialog>
    </div>
  );
}

function MenuItem({
  children,
  onClick,
  disabled,
  danger,
  title,
}: {
  children: React.ReactNode;
  onClick: () => void;
  disabled?: boolean;
  danger?: boolean;
  title?: string;
}) {
  return (
    <button
      type="button"
      role="menuitem"
      onClick={onClick}
      disabled={disabled}
      title={title}
      style={{
        background: "transparent",
        border: 0,
        padding: "8px 12px",
        textAlign: "left",
        cursor: disabled ? "not-allowed" : "pointer",
        opacity: disabled ? 0.45 : 1,
        color: danger ? "var(--danger, #e0506e)" : "var(--text)",
        fontSize: 13,
        borderRadius: 4,
        font: "inherit",
      }}
      onMouseEnter={(e) => {
        if (!disabled) {
          (e.currentTarget as HTMLButtonElement).style.background =
            "var(--bg-elev-2)";
        }
      }}
      onMouseLeave={(e) => {
        (e.currentTarget as HTMLButtonElement).style.background = "transparent";
      }}
    >
      {children}
    </button>
  );
}

function KeypairView({
  loading,
  user,
  keyType,
  comment,
  publicKey,
  publicError,
  privateKey,
  privateError,
  copiedField,
  onCopy,
  onClose,
  onSavePublic,
  onSavePrivate,
}: {
  loading: boolean;
  user: string;
  keyType: string;
  comment: string;
  publicKey?: string;
  publicError?: string;
  privateKey?: string;
  privateError?: string;
  copiedField: "public" | "private" | null;
  onCopy: (text: string, which: "public" | "private") => void;
  onClose: () => void;
  onSavePublic: ((content: string, force: boolean) => Promise<SaveResult>) | null;
  onSavePrivate: ((content: string) => Promise<SaveResult>) | null;
}) {
  return (
    <div
      style={{
        display: "flex",
        flexDirection: "column",
        gap: 12,
        textAlign: "left",
        alignItems: "stretch",
      }}
    >
      <div className={styles.muted} style={{ fontSize: 12, textAlign: "left" }}>
        <strong>User:</strong> {user} &middot; <strong>Type:</strong>{" "}
        {keyType || "—"}
        {comment && (
          <>
            {" "}
            &middot; <strong>Comment:</strong> {comment}
          </>
        )}
      </div>

      {loading ? (
        <div className={styles.muted}>Loading keypair…</div>
      ) : (
        <>
          <EditableKeySection
            label="Public key"
            initialContent={publicKey ?? ""}
            error={publicError}
            onCopy={(t) => onCopy(t, "public")}
            copied={copiedField === "public"}
            onSave={onSavePublic}
            rows={3}
          />
          <EditableKeySection
            label="Private key"
            initialContent={privateKey ?? ""}
            error={privateError}
            onCopy={(t) => onCopy(t, "private")}
            copied={copiedField === "private"}
            onSave={onSavePrivate}
            danger
            rows={9}
          />
        </>
      )}

      <div
        style={{
          display: "flex",
          justifyContent: "flex-end",
          marginTop: 4,
        }}
      >
        <button type="button" className={styles.btn} onClick={onClose}>
          Close
        </button>
      </div>
    </div>
  );
}

function EditableKeySection({
  label,
  initialContent,
  error,
  onCopy,
  copied,
  onSave,
  danger,
  rows,
}: {
  label: string;
  initialContent: string;
  error?: string;
  onCopy: (text: string) => void;
  copied: boolean;
  onSave: ((content: string, force: boolean) => Promise<SaveResult>) | null;
  danger?: boolean;
  rows: number;
}) {
  const [value, setValue] = useState(initialContent);
  const [saving, setSaving] = useState(false);
  const [savedAt, setSavedAt] = useState<number | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [saveAnyway, setSaveAnyway] = useState(false);

  useEffect(() => {
    setValue(initialContent);
    setSavedAt(null);
    setSaveError(null);
  }, [initialContent]);

  const dirty = value.trim() !== initialContent.trim() && value.trim().length > 0;
  const canSave = !!onSave && dirty && !saving;

  const onSaveClick = async () => {
    if (!onSave || !dirty) return;
    setSaving(true);
    setSaveError(null);
    setSavedAt(null);
    const r = await onSave(value, saveAnyway);
    setSaving(false);
    setSaveAnyway(!r.ok && r.needsForce === true);
    if (r.ok) {
      setSavedAt(Date.now());
      setTimeout(() => setSavedAt(null), 3000);
    } else {
      setSaveError(r.error);
    }
  };

  if (error) {
    return (
      <div style={{ textAlign: "left" }}>
        <strong style={{ fontSize: 13 }}>{label}</strong>
        <div
          className={styles.muted}
          style={{
            background: "var(--bg-elev-2)",
            border: "1px dashed var(--border)",
            borderRadius: 6,
            padding: "8px 10px",
            fontSize: 12,
            marginTop: 4,
          }}
        >
          {error}
        </div>
      </div>
    );
  }

  return (
    <div style={{ textAlign: "left" }}>
      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          marginBottom: 4,
          gap: 8,
        }}
      >
        <strong style={{ fontSize: 13 }}>
          {label}
          {danger && (
            <span
              style={{
                marginLeft: 8,
                color: "var(--danger, #e0506e)",
                fontWeight: 500,
                fontSize: 11,
              }}
            >
              (sensitive — don&apos;t paste anywhere persistent)
            </span>
          )}
        </strong>
        {value.trim() && (
          <button
            type="button"
            className={styles.btnGhost}
            style={{ fontSize: 11, padding: "3px 8px", flexShrink: 0 }}
            onClick={() => onCopy(value.trim())}
          >
            {copied ? "Copied!" : "Copy"}
          </button>
        )}
      </div>
      <textarea
        value={value}
        onChange={(e) => {
          setValue(e.target.value);
          setSaveAnyway(false);
        }}
        rows={rows}
        spellCheck={false}
        readOnly={!onSave}
        style={{
          width: "100%",
          boxSizing: "border-box",
          background: "var(--bg-elev-2)",
          border: `1px solid ${danger ? "rgba(255, 77, 109, 0.35)" : "var(--border)"}`,
          borderRadius: 6,
          padding: 10,
          fontSize: 11,
          fontFamily: "var(--mono)",
          color: "var(--text)",
          resize: "vertical",
          whiteSpace: "pre",
          overflowWrap: "normal",
          wordBreak: "normal",
          overflow: "auto",
          textAlign: "left",
          opacity: onSave ? 1 : 0.85,
        }}
      />
      {onSave && (
        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "flex-end",
            gap: 10,
            marginTop: 6,
          }}
        >
          {saveError && (
            <span
              style={{
                color: "var(--danger, #e0506e)",
                fontSize: 12,
                marginRight: "auto",
              }}
            >
              {saveError}
            </span>
          )}
          {savedAt && !saveError && (
            <span
              style={{
                color: "var(--ok, #4ade80)",
                fontSize: 12,
                fontWeight: 600,
              }}
            >
              Saved
            </span>
          )}
          <button
            type="button"
            onClick={onSaveClick}
            disabled={!canSave}
            className={canSave ? styles.btn : undefined}
            style={
              canSave
                ? { fontSize: 12, padding: "5px 14px" }
                : {
                    fontSize: 12,
                    padding: "5px 14px",
                    background: "var(--bg-elev-2)",
                    border: "1px solid var(--border)",
                    color: "var(--text-dim)",
                    borderRadius: 6,
                    cursor: "not-allowed",
                    fontWeight: 600,
                  }
            }
            title={
              !onSave
                ? "Read-only — no file on disk to write back to"
                : !dirty
                  ? "No changes to save"
                  : "Save changes"
            }
          >
            {saving ? "Saving…" : saveAnyway ? "Save anyway" : "Save"}
          </button>
        </div>
      )}
    </div>
  );
}
