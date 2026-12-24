"use client";

import { useActionState, useState, useTransition } from "react";
import { isSubdomainName } from "@/lib/domainName";
import styles from "@/components/page.module.css";

type Result =
  | { ok: true; message?: string; warning?: string; log?: string[] }
  | { ok: false; error: string; log?: string[] };

type Props = {
  domain: string;
  initialMode: "port" | "folder";
  initialUpstreamPort: number | null;
  initialFolderPath: string | null;
  initialIssueSsl: boolean;
  initialForceWwwRedirect: boolean;
  boundApp?: string | null;
  action: (prev: Result | null, fd: FormData) => Promise<Result>;
};

export default function EditRoutingForm({
  domain,
  initialMode,
  initialUpstreamPort,
  initialFolderPath,
  initialIssueSsl,
  initialForceWwwRedirect,
  boundApp,
  action,
}: Props) {
  const [state, formAction, pending] = useActionState<Result | null, FormData>(action, null);
  const [mode, setMode] = useState<"folder" | "port">(initialMode);
  const [port, setPort] = useState(initialUpstreamPort === null ? "" : String(initialUpstreamPort));
  const isSubdomain = isSubdomainName(domain);
  const movesApp = !!boundApp && mode === "port" && port !== "" && Number(port) !== initialUpstreamPort;

  const [, startTransition] = useTransition();
  function onSubmit(e: React.FormEvent<HTMLFormElement>) {
    e.preventDefault();
    const fd = new FormData(e.currentTarget);
    startTransition(() => formAction(fd));
  }

  return (
    <form onSubmit={onSubmit}>
      <div className={styles.formRow}>
        <label className={styles.field}>
          Mode
          <select
            name="mode"
            className={styles.select}
            value={mode}
            onChange={(e) => setMode(e.target.value as "folder" | "port")}
          >
            <option value="folder" disabled={!!boundApp}>Static folder</option>
            <option value="port">Reverse proxy to port</option>
          </select>
        </label>
        {mode === "folder" ? (
          <label className={styles.field}>
            Folder path
            <input
              name="folder_path"
              className={styles.input}
              defaultValue={initialFolderPath ?? `/var/www/${domain}`}
              placeholder={`/var/www/${domain}`}
              autoComplete="off"
            />
          </label>
        ) : (
          <label className={styles.field}>
            Upstream port
            <input
              name="upstream_port"
              type="number"
              min={boundApp ? 1024 : 1}
              max={65535}
              required
              value={port}
              onChange={(e) => setPort(e.target.value)}
              placeholder="3000"
              className={styles.input}
            />
          </label>
        )}
      </div>
      <div style={{ display: "flex", gap: 12, alignItems: "center", flexWrap: "wrap" }}>
        <label className={styles.checkbox}>
          <input type="checkbox" name="issue_ssl" defaultChecked={initialIssueSsl} />
          Auto-issue SSL
        </label>
        <label className={styles.checkbox}>
          <input
            type="checkbox"
            name="force_www_redirect"
            defaultChecked={initialForceWwwRedirect && !isSubdomain}
            disabled={isSubdomain}
          />
          Force www → non-www
          {isSubdomain ? (
            <span style={{ marginLeft: 8, opacity: 0.6, fontSize: "0.85em" }}>
              (only applies to apex domains)
            </span>
          ) : null}
        </label>
        <button type="submit" className={styles.btn} disabled={pending}>
          {pending ? (movesApp ? "Moving app..." : "Saving...") : movesApp ? "Save & restart app" : "Save"}
        </button>
      </div>
      {movesApp && (pending || state?.ok !== false) && (
        <div className={styles.muted} style={{ marginTop: 8 }}>
          {boundApp} moves to port {port} together with this domain. If it is running it restarts,
          which can take up to a minute. If it does not come up there, both go back to the old port.
        </div>
      )}
      {!pending && state?.ok === false && (
        <div className={styles.error} style={{ marginTop: 8, overflowWrap: "anywhere" }}>{state.error}</div>
      )}
      {!pending && state?.ok === true && (
        <div className={styles.notice} style={{ marginTop: 8, overflowWrap: "anywhere" }}>
          {state.message ?? "Routing updated."}
        </div>
      )}
      {!pending && state?.ok === true && state.warning && (
        <div className={styles.error} style={{ marginTop: 8, overflowWrap: "anywhere" }}>{state.warning}</div>
      )}
      {!pending && state?.log && (
        <details style={{ marginTop: 8 }}>
          <summary className={styles.muted} style={{ cursor: "pointer", fontSize: 12 }}>
            App log (last {state.log.length} lines)
          </summary>
          <pre className={styles.log}>{state.log.join("\n")}</pre>
        </details>
      )}
    </form>
  );
}
