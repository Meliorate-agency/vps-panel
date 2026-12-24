"use client";

import { useActionState, useState, useTransition } from "react";
import { useRouter } from "next/navigation";
import styles from "@/components/page.module.css";

type Result =
  | { ok: true; data?: { directives: string } }
  | { ok: false; error: string };

type Props = {
  domain: string;
  initialDirectives: string;
  readError: string | null;
  action: (prev: Result | null, fd: FormData) => Promise<Result>;
};

const EXAMPLE = `client_max_body_size 200m;
add_header X-Frame-Options "SAMEORIGIN" always;

location /ws/ {
    proxy_pass http://127.0.0.1:3001;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
}`;

export default function NginxCustomForm({ domain, initialDirectives, readError, action }: Props) {
  const [state, formAction, pending] = useActionState<Result | null, FormData>(action, null);
  const [text, setText] = useState(initialDirectives);
  const [saved, setSaved] = useState(initialDirectives);
  const [reading, startTransition] = useTransition();
  const router = useRouter();

  const savedNow = state?.ok === true ? (state.data?.directives ?? saved) : saved;
  const dirty = text.trim() !== savedNow.trim();

  function onSubmit(e: React.FormEvent<HTMLFormElement>) {
    e.preventDefault();
    const fd = new FormData(e.currentTarget);
    startTransition(() => formAction(fd));
  }

  if (state?.ok === true && state.data && state.data.directives !== saved) {
    setSaved(state.data.directives);
    setText(state.data.directives);
  }

  const lines = Math.min(Math.max(text.split("\n").length + 1, 6), 24);

  return (
    <form onSubmit={onSubmit}>
      <p className={styles.muted} style={{ marginTop: 0, marginBottom: 10 }}>
        Added inside the server blocks of {domain} (HTTP and HTTPS), right after{" "}
        <span className={styles.code}>server_name</span>. Use server-level directives or extra{" "}
        <span className={styles.code}>location</span> blocks; the panel already writes{" "}
        <span className={styles.code}>location /</span>. Saving runs{" "}
        <span className={styles.code}>nginx -t</span> first and keeps the old config if it fails.
      </p>
      {readError && (
        <div className={styles.error} style={{ marginBottom: 8 }}>
          The current directives could not be read, so they cannot be changed right now: {readError}
          <div style={{ marginTop: 8 }}>
            <button
              type="button"
              className={styles.btnGhost}
              disabled={reading}
              onClick={() => startTransition(() => router.refresh())}
            >
              {reading ? "Reading..." : "Try again"}
            </button>
          </div>
        </div>
      )}
      <textarea
        name="directives"
        className={styles.textarea}
        value={text}
        onChange={(e) => setText(e.target.value)}
        placeholder={readError ? undefined : EXAMPLE}
        readOnly={readError !== null}
        spellCheck={false}
        autoCapitalize="off"
        autoCorrect="off"
        autoComplete="off"
        rows={lines}
        style={{ width: "100%", boxSizing: "border-box", fontSize: 12 }}
        aria-label={`Custom nginx directives for ${domain}`}
      />
      <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap", marginTop: 8 }}>
        <button type="submit" className={styles.btn} disabled={pending || !dirty || readError !== null}>
          {pending ? "Testing and saving..." : "Save"}
        </button>
        {dirty && !pending && (
          <button type="button" className={styles.btnGhost} onClick={() => setText(savedNow)}>
            Discard changes
          </button>
        )}
      </div>
      {state?.ok === false && (
        <div
          className={styles.error}
          style={{ marginTop: 8, whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}
        >
          {state.error}
        </div>
      )}
      {state?.ok === true && !dirty && (
        <div className={styles.notice} style={{ marginTop: 8 }}>
          {savedNow.trim() ? "Saved. nginx -t passed and nginx was reloaded." : "Custom directives removed."}
        </div>
      )}
    </form>
  );
}
