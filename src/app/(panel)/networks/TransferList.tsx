"use client";

import Link from "next/link";
import { useState, useTransition } from "react";
import { useRouter } from "next/navigation";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import styles from "@/components/page.module.css";
import { KIND_LABEL, humanBytes, type ItemCheck, type TransferProgress, type TransferView } from "@/lib/transfers/types";
import CutoverPanel, { type CutoverActions } from "./CutoverPanel";
import local from "./transfers.module.css";

type Act = (id: string) => Promise<{ ok: true } | { ok: false; error: string }>;

type Props = {
  title: string;
  intro: string;
  transfers: TransferView[];
  now: number;
  accept?: Act;
  decline?: Act;
  retry?: Act;
  discard?: Act;
  cutover?: CutoverActions;
};

const TONE: Record<string, "ok" | "warn" | "danger" | "muted" | "info"> = {
  pending: "warn",
  waiting: "warn",
  accepted: "info",
  packing: "info",
  pulling: "info",
  installing: "info",
  done: "ok",
  failed: "danger",
  declined: "muted",
  expired: "muted",
  discarded: "muted",
  cancelled: "muted",
};

const LEVEL: Record<string, { text: string; tone: "ok" | "warn" | "danger" }> = {
  ok: { text: "OK", tone: "ok" },
  warn: { text: "note", tone: "warn" },
  block: { text: "blocked", tone: "danger" },
};

function when(ms: number, now: number): string {
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return new Date(ms).toISOString().slice(0, 16).replace("T", " ");
}

const STEPS = ["Accept", "Pack", "Download", "Install"];

function stepOf(t: TransferView): number | null {
  if (t.state === "pending" || t.state === "waiting") return 0;
  if (t.state === "accepted" || t.state === "packing") return 1;
  if (t.state === "pulling") return 2;
  if (t.state === "installing") return t.direction === "in" || t.progress?.stage === "installing" ? 3 : 2;
  return null;
}

function Progress({ t, now }: { t: TransferView; now: number }) {
  const step = stepOf(t);
  if (step === null) return null;
  const p: TransferProgress | null = t.progress;
  const stale = p ? now - p.at > 60_000 : false;
  return (
    <div className={local.progress}>
      <ol className={local.steps}>
        {STEPS.map((s, i) => (
          <li key={s} className={i < step ? local.stepDone : i === step ? local.stepNow : local.step} aria-current={i === step ? "step" : undefined}>
            {s}
          </li>
        ))}
      </ol>
      {p && p.percent !== null && (
        <div className={local.bar} role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={p.percent}>
          <div className={local.barFill} style={{ width: `${p.percent}%` }} />
        </div>
      )}
      {p && (p.percent !== null || p.line) && (
        <div className={local.sub}>
          {p.percent !== null ? `${p.percent}%` : ""}
          {p.percent !== null && p.line ? " · " : ""}
          {p.line}
          {stale ? ` (${when(p.at, now)})` : ""}
        </div>
      )}
    </div>
  );
}

function checkFor(checks: ItemCheck[], kind: string, name: string): ItemCheck | undefined {
  return checks.find((c) => c.kind === kind && c.name === name);
}

export default function TransferList({ title, intro, transfers, now, accept, decline, retry, discard, cutover }: Props) {
  if (transfers.length === 0) return null;
  return (
    <div className={styles.section}>
      <h2 className={styles.sectionTitle}>{title}</h2>
      <div className={local.intro}>{intro}</div>
      <div className={local.list}>
        {transfers.map((t) => (
          <TransferCard key={`${t.direction}:${t.id}`} t={t} now={now} accept={accept} decline={decline} retry={retry} discard={discard} cutover={cutover} />
        ))}
      </div>
    </div>
  );
}

function TransferCard({
  t,
  now,
  accept,
  decline,
  retry,
  discard,
  cutover,
}: {
  t: TransferView;
  now: number;
  accept?: Act;
  decline?: Act;
  retry?: Act;
  discard?: Act;
  cutover?: CutoverActions;
}) {
  const router = useRouter();
  const [error, setError] = useState<string | null>(null);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const [pending, start] = useTransition();
  const run = (fn: Act | undefined) => {
    if (!fn) return;
    setError(null);
    start(async () => {
      const r = await fn(t.id);
      if (!r.ok) setError(r.error);
      setConfirmDiscard(false);
      router.refresh();
    });
  };
  const checks = t.check?.items ?? [];
  const general = (t.check?.general ?? []).filter((c) => c.level !== "ok");
  const results = new Map(t.results.map((r) => [r.key, r.text]));
  const skipped = new Map(t.skipped.map((r) => [r.key, r.text]));
  const blocked = checks.filter((c) => c.level === "block").length;
  const incoming = t.direction === "in";
  const peer = incoming ? `from ${t.peerName}` : `to ${t.peerName}`;
  const open = incoming && t.state === "pending";
  return (
    <div className={local.card}>
      <div className={local.head}>
        <div className={local.headText}>
          <strong>
            {t.items.length} item(s) {peer}
          </strong>
          <span className={local.sub}>
            {t.peerUrl} · {t.networkName} · {humanBytes(t.totalBytes)} · {when(t.createdAt, now)}
          </span>
        </div>
        <StatusBadge text={t.stateText} tone={TONE[t.state] ?? "muted"} />
      </div>

      <Progress t={t} now={now} />

      {t.error && <div className={local.problem}>{t.error}</div>}
      {open && t.expiresAt && (
        <div className={local.sub}>Expires in {Math.max(1, Math.round((t.expiresAt - now) / 3600_000))} h if nobody answers.</div>
      )}
      {general.map((g) => (
        <div key={g.name} className={g.level === "block" ? local.problem : local.note}>
          {g.message}
        </div>
      ))}
      {[...t.warnings].map((w) => (
        <div key={w} className={local.note}>
          {w}
        </div>
      ))}

      <details className={local.details} open={open}>
        <summary>
          What it holds{open && blocked > 0 ? ` (${blocked} blocked here)` : ""}
        </summary>
        <ul className={local.items}>
          {t.items.map((i) => {
            const key = `${i.kind}:${i.name}`;
            const c = checkFor(checks, i.kind, i.name);
            const result = results.get(key);
            const skip = skipped.get(key);
            return (
              <li key={key} className={local.item}>
                <div className={local.itemHead}>
                  <span className={local.kind}>{KIND_LABEL[i.kind] ?? i.kind}</span>
                  <span className={local.name}>{i.kind === "ssh" ? i.detail : i.name}</span>
                  {i.bytes > 0 && <span className={local.size}>{humanBytes(i.bytes)}</span>}
                  {result ? (
                    <StatusBadge text="installed" tone="ok" />
                  ) : skip ? (
                    <StatusBadge text="not installed" tone="danger" />
                  ) : c && t.state !== "done" ? (
                    <StatusBadge text={LEVEL[c.level]?.text ?? c.level} tone={LEVEL[c.level]?.tone ?? "warn"} />
                  ) : null}
                </div>
                {i.kind !== "ssh" && i.detail && <div className={local.detail}>{i.detail}</div>}
                {result && result !== "installed" && <div className={local.detail}>{result}</div>}
                {skip && <div className={local.problemText}>{skip}</div>}
                {!result && !skip && c && c.level !== "ok" && (
                  <div className={c.level === "block" ? local.problemText : local.noteText}>{c.message}</div>
                )}
              </li>
            );
          })}
        </ul>
      </details>

      {t.notes.length > 0 && (
        <ul className={local.notes}>
          {t.notes.map((n) => (
            <li key={n}>{n}</li>
          ))}
        </ul>
      )}

      {t.cutover && cutover && <CutoverPanel id={t.id} peer={t.peerName} c={t.cutover} act={cutover} />}

      {error && (
        <div role="alert" className={styles.error}>
          {error}
        </div>
      )}

      {open && accept && (
        <div className={local.note}>
          <strong>Accept only from a server you fully trust.</strong> Its apps run their own code here, its
          sites bring their own web server settings, its databases and mail are loaded as sent, and its SSH
          login keys can sign in to this server. The panel writes the app services itself and checks names and
          folders, but it cannot judge what the sent code and settings do.
        </div>
      )}

      <div className={local.actions}>
        {t.taskId && (
          <Link className={styles.btnGhost} href={`/tasks/${encodeURIComponent(t.taskId)}`}>
            Task log
          </Link>
        )}
        {open && decline && (
          <button type="button" className={styles.btnGhost} disabled={pending} onClick={() => run(decline)}>
            Decline
          </button>
        )}
        {open && accept && (
          <button
            type="button"
            className={styles.btn}
            disabled={pending || t.check?.can_accept === false}
            aria-busy={pending}
            onClick={() => run(accept)}
            title={t.check?.can_accept === false ? "Nothing of it can be installed here" : undefined}
          >
            {pending ? "Working..." : blocked > 0 ? `Accept the ${t.items.length - blocked} that fit` : "Accept"}
          </button>
        )}
        {incoming && t.state === "failed" && retry && (
          <button type="button" className={styles.btn} disabled={pending} onClick={() => run(retry)}>
            Try again
          </button>
        )}
        {incoming && (t.state === "failed" || t.state === "accepted") && discard && !confirmDiscard && (
          <button type="button" className={styles.btnGhost} disabled={pending} onClick={() => setConfirmDiscard(true)}>
            Discard
          </button>
        )}
        {confirmDiscard && (
          <>
            <span className={local.sub}>Removes everything this transfer installed here so far.</span>
            <button type="button" className={styles.btnGhost} disabled={pending} onClick={() => setConfirmDiscard(false)}>
              Keep
            </button>
            <button type="button" className={styles.btnDanger} disabled={pending} onClick={() => run(discard)}>
              Discard
            </button>
          </>
        )}
      </div>
    </div>
  );
}
