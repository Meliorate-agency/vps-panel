"use client";

import Link from "next/link";
import { useState, useTransition } from "react";
import { useRouter } from "next/navigation";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import styles from "@/components/page.module.css";
import { KIND_LABEL, type CutoverView } from "@/lib/transfers/types";
import local from "./transfers.module.css";

type Res = { ok: true } | { ok: false; error: string };

export type CutoverActions = {
  totpRequired: boolean;
  pointDns: (id: string) => Promise<{ ok: true; changed: number; missing: string[] } | { ok: false; error: string }>;
  pointDnsBack: (id: string) => Promise<Res>;
  syncMail: (id: string) => Promise<Res>;
  remove: (input: { id: string; withZones: boolean; password: string; totp: string }) => Promise<{ ok: true; taskId: string } | { ok: false; error: string }>;
};

const SYNC_TONE: Record<string, "ok" | "danger" | "info" | "muted"> = { done: "ok", failed: "danger", packing: "info", installing: "info" };

export default function CutoverPanel({ id, peer, c, act }: { id: string; peer: string; c: CutoverView; act: CutoverActions }) {
  const router = useRouter();
  const [error, setError] = useState<string | null>(null);
  const [info, setInfo] = useState<string | null>(null);
  const [removing, setRemoving] = useState(false);
  const [withZones, setWithZones] = useState(false);
  const [password, setPassword] = useState("");
  const [totp, setTotp] = useState("");
  const [pending, start] = useTransition();
  const run = (fn: () => Promise<Res | { ok: true; changed: number; missing: string[] }>, done?: (r: never) => string | null) => {
    setError(null);
    setInfo(null);
    start(async () => {
      const r = await fn();
      if (!r.ok) setError(r.error);
      else if (done) setInfo(done(r as never));
      router.refresh();
    });
  };
  const syncRunning = c.syncs.some((s) => s.state === "packing" || s.state === "installing");
  const removed = !!c.removedAt || c.removeState === "running";
  const sample = c.names.find((n) => !n.startsWith("mail.")) ?? c.names[0] ?? "name";
  const ready = password.length > 0 && (!act.totpRequired || totp.trim().length >= 6);

  return (
    <div className={local.cutover}>
      <h3 className={local.cutoverTitle}>Switch over to {peer}</h3>
      <ol className={local.steps}>
        <li>
          <strong>Check it on {peer}.</strong>{" "}
          {c.ipv4 || c.ipv6 ? (
            <>
              Before DNS changes, open a moved site from your computer with its name pinned to the new address, for example{" "}
              <code className={styles.code}>
                curl --resolve {sample}:443:{c.ipv4 ?? `[${c.ipv6}]`} https://{sample}
              </code>
              .
            </>
          ) : (
            "Its address arrives with the next status check."
          )}
        </li>
        <li>
          <strong>Point DNS at {peer}.</strong>{" "}
          {c.names.length === 0 && c.zonesMoved.length === 0 ? (
            "Nothing with a name moved."
          ) : (
            <>
              Changes the A/AAAA records {c.names.length > 0 && <>of {c.names.join(", ")} </>}
              {c.zonesMoved.length > 0 && <>{c.names.length > 0 ? "and every record " : ""}in the moved zone{c.zonesMoved.length > 1 ? "s" : ""} </>}
              that point at this server to {[c.ipv4, c.ipv6].filter(Boolean).join(" and ")}, in the zones this server hosts. Traffic moves within the
              records&apos; TTL.
              {c.zonesMoved.length > 0 && (
                <>
                  {" "}
                  The zone{c.zonesMoved.length > 1 ? "s" : ""} {c.zonesMoved.join(", ")} also moved: set the name servers at the registrar to{" "}
                  {c.ns.length ? c.ns.join(" and ") : `${peer}'s name servers`} when you want {peer} to answer for them.
                </>
              )}
            </>
          )}
          {c.autoDns && (
            <div className={local.cutoverNote}>
              {c.autoDnsAt
                ? c.autoDnsError
                  ? `The automatic redirect did not finish: ${c.autoDnsError}`
                  : `Redirected automatically when ${peer} finished installing, until the registrar changes the name servers.`
                : c.autoDnsError
                  ? `The automatic redirect did not finish yet and is tried again: ${c.autoDnsError}`
                  : `Redirects automatically as soon as ${peer}'s address is known.`}
            </div>
          )}
          {c.zonesMoved.length > 0 && c.dns.length > 0 && c.ns.length > 0 && (
            <div className={local.cutoverNote}>
              {c.zonesMoved.map((z) => (
                <div key={z}>
                  <StatusBadge text={c.nsMoved.includes(z) ? "Name servers changed" : "Waiting for registrar"} tone={c.nsMoved.includes(z) ? "ok" : "info"} /> {z}
                  {c.nsMoved.includes(z) ? `: ${peer} answers for it now, the redirect here is no longer used.` : ""}
                </div>
              ))}
            </div>
          )}
          {c.dns.length > 0 && (
            <ul className={local.notes}>
              {c.dns.map((d) => (
                <li key={d.id}>
                  {d.name} {d.type}: {d.from} → {d.to}
                </li>
              ))}
            </ul>
          )}
          <div className={local.actions}>
            {(c.names.length > 0 || c.zonesMoved.length > 0) && !removed && (
              <button type="button" className={styles.btn} disabled={pending} onClick={() => run(() => act.pointDns(id), (r: { changed: number; missing: string[] }) => `${r.changed} record(s) changed.${r.missing.length ? ` No record here pointed ${r.missing.join(", ")} at this server.` : ""}`)}>
                {c.dnsAt ? "Point DNS again" : "Point DNS at new server"}
              </button>
            )}
            {c.dns.length > 0 && !removed && (
              <button type="button" className={styles.btnGhost} disabled={pending} onClick={() => run(() => act.pointDnsBack(id))}>
                Point back here
              </button>
            )}
          </div>
        </li>
        {c.mailDomains.length > 0 && (
          <li>
            <strong>Sync mail again.</strong> Brings over mail that reached this server since the copy ({c.mailDomains.join(", ")}). Messages {peer} has
            already are skipped, so it is safe to run more than once; run it again once MX points at {peer}.
            {c.syncs.length > 0 && (
              <ul className={local.notes}>
                {c.syncs.slice(0, 3).map((s) => (
                  <li key={s.id}>
                    <StatusBadge text={s.stateText} tone={SYNC_TONE[s.state] ?? "muted"} /> {new Date(s.createdAt).toISOString().slice(0, 16).replace("T", " ")}
                    {s.result ? ` · ${s.result}` : ""}
                    {s.error ? ` · ${s.error}` : ""}
                  </li>
                ))}
              </ul>
            )}
            <div className={local.actions}>
              {!removed && (
                <button type="button" className={styles.btn} disabled={pending || syncRunning} onClick={() => run(() => act.syncMail(id))}>
                  {syncRunning ? "Syncing…" : "Sync mail again"}
                </button>
              )}
            </div>
          </li>
        )}
        <li>
          <strong>Remove from old server.</strong>{" "}
          {c.removeState === "running" ? (
            "Removing the transferred items from this server…"
          ) : c.removedAt ? (
            "The transferred items were removed from this server."
          ) : (
            <>
              {c.removeState === "failed" && (
                <>The last removal did not finish; its log says what stayed here. Run it again to remove the rest. </>
              )}
              Deletes from this server what {peer} installed: {c.removable.length} item(s)
              {c.notInstalled > 0 ? ` (${c.notInstalled} that were not installed there stay here)` : ""}. Databases, mail and app folders are deleted for
              good. Do this only after {peer} works and DNS points at it.
            </>
          )}
          {c.removeTaskId && (
            <div className={local.actions}>
              <Link className={styles.btnGhost} href={`/tasks/${encodeURIComponent(c.removeTaskId)}`}>
                Removal log
              </Link>
            </div>
          )}
          {!removed && !removing && c.removable.length > 0 && (
            <div className={local.actions}>
              <button type="button" className={styles.btnDanger} disabled={pending} onClick={() => setRemoving(true)}>
                {c.removeState === "failed" ? "Try the removal again…" : "Remove from old server…"}
              </button>
            </div>
          )}
          {removing && !removed && (
            <form
              className={local.removeForm}
              autoComplete="off"
              onSubmit={(e) => {
                e.preventDefault();
                setError(null);
                start(async () => {
                  const r = await act.remove({ id, withZones, password, totp });
                  if (!r.ok) setError(r.error);
                  else {
                    setRemoving(false);
                    setPassword("");
                    setTotp("");
                  }
                  router.refresh();
                });
              }}
            >
              <ul className={local.notes}>
                {c.removable
                  .filter((i) => i.kind !== "zone" || withZones)
                  .map((i) => (
                    <li key={`${i.kind}:${i.name}`}>
                      {KIND_LABEL[i.kind] ?? i.kind} {i.kind === "ssh" ? i.detail : i.name}
                    </li>
                  ))}
              </ul>
              {c.zonesMoved.length > 0 && (
                <label className={local.check}>
                  <input type="checkbox" checked={withZones} onChange={(e) => setWithZones(e.target.checked)} />
                  <span>
                    Also delete the DNS zone{c.zonesMoved.length > 1 ? "s" : ""} {c.zonesMoved.join(", ")} here (only once the registrar points at {peer}&apos;s
                    name servers)
                  </span>
                </label>
              )}
              <input
                className={styles.input}
                type="password"
                placeholder="Your panel password"
                aria-label="Your panel password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                autoComplete="current-password"
              />
              {act.totpRequired && (
                <input
                  className={styles.input}
                  placeholder="Two-factor code"
                  aria-label="Two-factor code"
                  value={totp}
                  onChange={(e) => setTotp(e.target.value)}
                  inputMode="numeric"
                  autoComplete="one-time-code"
                  maxLength={8}
                />
              )}
              <div className={local.actions}>
                <button type="button" className={styles.btnGhost} disabled={pending} onClick={() => setRemoving(false)}>
                  Keep everything
                </button>
                <button type="submit" className={styles.btnDanger} disabled={pending || !ready} aria-busy={pending}>
                  {pending ? "Removing…" : "Remove these from this server"}
                </button>
              </div>
            </form>
          )}
        </li>
      </ol>
      {info && <div className={local.note}>{info}</div>}
      {error && (
        <div role="alert" className={styles.error}>
          {error}
        </div>
      )}
    </div>
  );
}
