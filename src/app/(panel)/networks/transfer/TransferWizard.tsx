"use client";

import Link from "next/link";
import { useCallback, useEffect, useMemo, useRef, useState, useTransition } from "react";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import styles from "@/components/page.module.css";
import rs from "../../settings/serverReset.module.css";
import tl from "../transfers.module.css";
import {
  EMPTY_SELECTION,
  KIND_LABEL,
  groupByDomain,
  humanBytes,
  manifestItems,
  selectionCount,
  sshItemName,
  type TransferCheck,
  type TransferInventory,
  type TransferManifest,
  type TransferSelection,
} from "@/lib/transfers/types";
import type { TransferCheckResult, TransferInventoryResult } from "@/server-actions/transfers";

type Props = {
  networkId: string;
  to: string;
  load: (networkId: string, to: string) => Promise<TransferInventoryResult>;
  check: (networkId: string, to: string, selection: TransferSelection) => Promise<TransferCheckResult>;
  send: (input: { networkId: string; to: string; selection: TransferSelection; redirectDns: boolean; password: string; totp: string }) => Promise<
    { ok: true; id: string } | { ok: false; error: string }
  >;
};

const NO_ANSWER = "The panel did not answer. Check your connection and try again.";

type Stage = "loading" | "choose" | "check" | "confirm" | "sent";
type Key = string;

const LEVEL: Record<string, { text: string; tone: "ok" | "warn" | "danger" }> = {
  ok: { text: "OK", tone: "ok" },
  warn: { text: "note", tone: "warn" },
  block: { text: "blocked", tone: "danger" },
};

function toSelection(keys: Set<Key>, stop: Set<string>, keep: Set<string>): TransferSelection {
  const sel: TransferSelection = { ...EMPTY_SELECTION, ssh_keys: [] };
  const lists: Record<string, string[]> = { app: [], site: [], zone: [], postgres: [], mariadb: [], mail: [], keypair: [] };
  for (const k of keys) {
    const i = k.indexOf(":");
    const kind = k.slice(0, i);
    const name = k.slice(i + 1);
    if (kind === "ssh") {
      const [user, fingerprint] = name.split(" ");
      sel.ssh_keys.push({ user, fingerprint });
    } else {
      lists[kind]?.push(name);
    }
  }
  sel.apps = lists.app;
  sel.sites = lists.site;
  sel.zones = lists.zone;
  sel.postgres = lists.postgres;
  sel.mariadb = lists.mariadb;
  sel.mail = lists.mail;
  sel.keypairs = lists.keypair;
  sel.stop_apps = sel.apps.filter((a) => stop.has(a) || keep.has(a));
  sel.keep_stopped = sel.apps.filter((a) => keep.has(a));
  return sel;
}

export default function TransferWizard({ networkId, to, load, check, send }: Props) {
  const [stage, setStage] = useState<Stage>("loading");
  const [inv, setInv] = useState<TransferInventory | null>(null);
  const [target, setTarget] = useState<{ name: string; url: string } | null>(null);
  const [totpRequired, setTotpRequired] = useState(false);
  const [keys, setKeys] = useState<Set<Key>>(new Set());
  const [stop, setStop] = useState<Set<string>>(new Set());
  const [keep, setKeep] = useState<Set<string>>(new Set());
  const [redirectDns, setRedirectDns] = useState(false);
  const [result, setResult] = useState<{ manifest: TransferManifest; check: TransferCheck } | null>(null);
  const [password, setPassword] = useState("");
  const [totp, setTotp] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pending, start] = useTransition();

  const read = useCallback(() => {
    setError(null);
    load(networkId, to)
      .then((r) => {
        if (!r.ok) {
          setError(r.error);
          return;
        }
        setInv(r.inventory);
        setTarget(r.target);
        setTotpRequired(r.totpRequired);
        setStage((s) => (s === "loading" ? "choose" : s));
      })
      .catch(() => setError(NO_ANSWER));
  }, [load, networkId, to]);

  const loaded = useRef(false);
  useEffect(() => {
    if (loaded.current) return;
    loaded.current = true;
    read();
  }, [read]);

  const selection = useMemo(() => toSelection(keys, stop, keep), [keys, stop, keep]);
  const count = selectionCount(selection);
  const zonesMoving = (result?.manifest.zones ?? [])
    .map((z) => z.name)
    .filter((n) => !result?.check.items.some((c) => c.kind === "zone" && c.name === n && c.level === "block"));

  const runCheck = () => {
    setError(null);
    start(async () => {
      const r = await check(networkId, to, selection).catch(() => ({ ok: false as const, error: NO_ANSWER }));
      if (!r.ok) {
        setError(r.error);
        return;
      }
      setResult({ manifest: r.manifest, check: r.check });
      setStage("check");
    });
  };

  const submit = (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    start(async () => {
      const r = await send({ networkId, to, selection, redirectDns: redirectDns && zonesMoving.length > 0, password, totp }).catch(
        () => ({ ok: false as const, error: NO_ANSWER }),
      );
      if (!r.ok) {
        setError(r.error);
        return;
      }
      setPassword("");
      setTotp("");
      setStage("sent");
    });
  };

  if (stage === "loading") {
    return error ? (
      <>
        <div role="alert" className={styles.error}>
          {error}
        </div>
        <button type="button" className={styles.btn} onClick={read}>
          Try again
        </button>{" "}
        <Link className={styles.btnGhost} href="/networks">
          Back to My Networks
        </Link>
      </>
    ) : (
      <div className={styles.muted}>Reading what this server holds…</div>
    );
  }
  if (!inv || !target) return null;

  if (stage === "sent") {
    return (
      <div className={styles.section}>
        <h2 className={styles.sectionTitle}>Request sent</h2>
        <p>
          {target.name} now shows the request under Incoming transfers and in its notifications. Nothing moves until
          someone accepts it there (in its panel or with its MCP tool transfers.accept). Then this server packs the items
          and {target.name} downloads and installs them. You can follow it under Outgoing transfers.
        </p>
        <div className={rs.footer}>
          <Link className={styles.btn} href="/networks">
            Back to My Networks
          </Link>
        </div>
      </div>
    );
  }

  if (stage === "choose") {
    return (
      <Chooser
        inv={inv}
        keys={keys}
        setKeys={setKeys}
        count={count}
        target={target.name}
        pending={pending}
        error={error}
        onNext={runCheck}
      />
    );
  }

  if (!result) return null;
  const items = manifestItems(result.manifest);
  const checks = result.check.items;
  const blocked = checks.filter((c) => c.level === "block").length;
  const apps = result.manifest.apps ?? [];
  const extras = items.filter((i) => !keys.has(`${i.kind}:${i.name}`)).length;

  if (stage === "check") {
    return (
      <div className={styles.section}>
        <h2 className={styles.sectionTitle}>Check with {target.name}</h2>
        <div className={tl.intro}>
          {items.length} item(s), about {humanBytes(result.manifest.total_bytes)}
          {result.check.free_bytes !== null ? `; ${humanBytes(result.check.free_bytes)} free on ${target.name}` : ""}.
          {extras > 0 && " Items marked “included” come along because something you picked needs them."}
        </div>
        {result.check.general
          .filter((g) => g.level !== "ok")
          .map((g) => (
            <div key={g.name} className={g.level === "block" ? tl.problem : tl.note}>
              {g.message}
            </div>
          ))}
        {(result.manifest.warnings ?? []).map((w) => (
          <div key={w} className={tl.note}>
            {w}
          </div>
        ))}
        <ul className={tl.items}>
          {items.map((i) => {
            const c = checks.find((x) => x.kind === i.kind && x.name === i.name);
            const app = i.kind === "app" ? apps.find((a) => a.name === i.name) : undefined;
            return (
              <li key={`${i.kind}:${i.name}`} className={tl.item}>
                <div className={tl.itemHead}>
                  <span className={tl.kind}>{KIND_LABEL[i.kind] ?? i.kind}</span>
                  <span className={tl.name}>{i.kind === "ssh" ? i.detail : i.name}</span>
                  {i.bytes > 0 && <span className={tl.size}>{humanBytes(i.bytes)}</span>}
                  {!keys.has(`${i.kind}:${i.name}`) && <span className={tl.size}>included</span>}
                  {c && <StatusBadge text={LEVEL[c.level]?.text ?? c.level} tone={LEVEL[c.level]?.tone ?? "warn"} />}
                </div>
                {i.kind !== "ssh" && i.detail && <div className={tl.detail}>{i.detail}</div>}
                {c && c.level !== "ok" && <div className={c.level === "block" ? tl.problemText : tl.noteText}>{c.message}</div>}
                {app && (
                  <div className={rs.items}>
                    <label className={rs.option}>
                      <input
                        type="checkbox"
                        checked={stop.has(app.name) || keep.has(app.name)}
                        disabled={keep.has(app.name)}
                        onChange={(e) => {
                          const n = new Set(stop);
                          if (e.target.checked) n.add(app.name);
                          else n.delete(app.name);
                          setStop(n);
                        }}
                      />
                      <span>Stop it here while its files are copied (safe copy of SQLite and other files it writes)</span>
                    </label>
                    <label className={rs.option}>
                      <input
                        type="checkbox"
                        checked={keep.has(app.name)}
                        onChange={(e) => {
                          const n = new Set(keep);
                          if (e.target.checked) n.add(app.name);
                          else n.delete(app.name);
                          setKeep(n);
                        }}
                      />
                      <span>Leave it stopped here afterwards (nothing writes to the old copy while you switch DNS)</span>
                    </label>
                  </div>
                )}
              </li>
            );
          })}
        </ul>
        {error && (
          <div role="alert" className={styles.error}>
            {error}
          </div>
        )}
        <div className={`${rs.footer} ${rs.sticky}`}>
          <span className={styles.muted}>{blocked > 0 ? `${blocked} blocked item(s) are left out` : "Everything fits"}</span>
          <button type="button" className={styles.btnGhost} onClick={() => setStage("choose")} disabled={pending}>
            Back
          </button>
          <button
            type="button"
            className={styles.btn}
            disabled={!result.check.can_accept || pending}
            onClick={() => {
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

  const ready = password.length > 0 && (!totpRequired || totp.trim().length >= 6);
  return (
    <form className={styles.section} onSubmit={submit} autoComplete="off">
      <h2 className={styles.sectionTitle}>Send the request</h2>
      <div className={tl.intro}>
        {items.length - blocked} item(s) go to {target.name} ({target.url}) once it accepts. Everything keeps running on
        this server: a transfer only copies. Moving DNS and removing the items here are separate steps afterwards.
      </div>
      {zonesMoving.length > 0 && (
        <label className={rs.item}>
          <input type="checkbox" checked={redirectDns} onChange={(e) => setRedirectDns(e.target.checked)} />
          <span>
            <span className={rs.itemLabel}>Redirect {zonesMoving.join(", ")} to {target.name} from here until the registrar changes the name servers</span>
            <span className={rs.itemDetail}>
              The registrar still sends visitors to this server&apos;s name servers. With this on, as soon as {target.name} has installed the
              zone{zonesMoving.length > 1 ? "s" : ""}, this server&apos;s A/AAAA records that point here are changed to {target.name}&apos;s
              address, the same records {target.name} changed in its copy. Point back here undoes it.
            </span>
          </span>
        </label>
      )}
      <label className={rs.field}>
        <span>Your panel password</span>
        <input
          className={styles.input}
          type="password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          autoComplete="current-password"
        />
      </label>
      {totpRequired && (
        <label className={rs.field}>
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
      <div className={rs.footer}>
        <button type="button" className={styles.btnGhost} onClick={() => setStage("check")} disabled={pending}>
          Back
        </button>
        <button type="submit" className={styles.btn} disabled={!ready || pending} aria-busy={pending}>
          {pending ? "Sending..." : `Send to ${target.name}`}
        </button>
      </div>
    </form>
  );
}

type Entry = { key: Key; label: string; detail?: string; problem?: string | null; hints?: Key[] };

function Chooser({
  inv,
  keys,
  setKeys,
  count,
  target,
  pending,
  error,
  onNext,
}: {
  inv: TransferInventory;
  keys: Set<Key>;
  setKeys: (k: Set<Key>) => void;
  count: number;
  target: string;
  pending: boolean;
  error: string | null;
  onNext: () => void;
}) {
  const { groups, otherSites, otherApps, otherMail } = useMemo(() => groupByDomain(inv), [inv]);
  const appEntry = (name: string): Entry => {
    const a = inv.apps.find((x) => x.name === name)!;
    return {
      key: `app:${name}`,
      label: name,
      detail: [a.runtime, a.subdomain, `port ${a.port}`].filter(Boolean).join(" · "),
      problem: a.problem,
      hints: [...a.postgres_hints.map((d) => `postgres:${d}`), ...a.mariadb_hints.map((d) => `mariadb:${d}`)],
    };
  };
  const mailEntry = (name: string): Entry => {
    const m = inv.mail.find((x) => x.name === name)!;
    return {
      key: `mail:${name}`,
      label: `Mail for ${name}`,
      detail: `${m.mailboxes.length} mailbox(es)${m.mailboxes.length ? `: ${m.mailboxes.slice(0, 6).join(", ")}${m.mailboxes.length > 6 ? ", …" : ""}` : ""}; ${m.forwarders} forwarder(s); with saved mail and DKIM key`,
    };
  };
  const siteEntry = (d: string): Entry => {
    const s = inv.sites.find((x) => x.domain === d)!;
    return { key: `site:${d}`, label: d, detail: [s.mode === "folder" ? "static folder" : "proxy", s.routes_app ? `routes app ${s.routes_app}` : ""].filter(Boolean).join(" · ") };
  };

  const cards: { title: string; hint?: string; entries: Entry[] }[] = [];
  for (const g of groups) {
    const entries: Entry[] = [{ key: `zone:${g.domain}`, label: `DNS zone ${g.domain}`, detail: "all its records" }];
    entries.push(...g.sites.map(siteEntry), ...g.apps.map(appEntry));
    if (g.mail) entries.push(mailEntry(g.mail));
    cards.push({ title: g.domain, entries });
  }
  if (otherSites.length) cards.push({ title: "Sites", hint: "No DNS zone for them on this server.", entries: otherSites.map(siteEntry) });
  if (otherApps.length) cards.push({ title: "Apps without a domain here", entries: otherApps.map(appEntry) });
  if (otherMail.length) cards.push({ title: "Mail domains", hint: "No DNS zone for them on this server.", entries: otherMail.map(mailEntry) });
  if (inv.postgres.length) {
    cards.push({
      title: "PostgreSQL databases",
      hint: "With the roles that own them or hold grants on them.",
      entries: inv.postgres.map((d) => ({ key: `postgres:${d.name}`, label: d.name, detail: d.owner ? `owner ${d.owner}` : undefined })),
    });
  }
  if (inv.mariadb.length) {
    cards.push({
      title: "MariaDB databases",
      hint: "With the accounts that have access to them.",
      entries: inv.mariadb.map((d) => ({ key: `mariadb:${d.name}`, label: d.name })),
    });
  }
  for (const u of inv.ssh_users) {
    cards.push({
      title: `SSH login keys of ${u.user}`,
      hint: `Added to ${u.user}'s authorized keys on ${target}. The user must exist there.`,
      entries: u.keys.map((k) => ({
        key: `ssh:${sshItemName({ user: u.user, fingerprint: k.fingerprint })}`,
        label: k.comment || k.key_type,
        detail: `${k.key_type} ${k.fingerprint}`,
      })),
    });
  }
  if (inv.keypairs.length) {
    cards.push({
      title: "Key pairs of root",
      hint: "Deploy keys in /root/.ssh with their ~/.ssh/config Host block. An app's own deploy key comes with the app.",
      entries: inv.keypairs.map((k) => ({ key: `keypair:${k}`, label: k })),
    });
  }

  const toggle = (e: Entry, on: boolean) => {
    const n = new Set(keys);
    if (on) {
      n.add(e.key);
      for (const h of e.hints ?? []) n.add(h);
    } else n.delete(e.key);
    setKeys(n);
  };
  const setMany = (entries: Entry[], on: boolean) => {
    const n = new Set(keys);
    for (const e of entries) {
      if (e.problem) continue;
      if (on) {
        n.add(e.key);
        for (const h of e.hints ?? []) n.add(h);
      } else n.delete(e.key);
    }
    setKeys(n);
  };

  return (
    <div>
      {inv.errors.length > 0 && <div className={tl.note}>Not everything could be read: {inv.errors.join("; ")}</div>}
      <div className={rs.toolbar}>
        <button type="button" className={styles.btnGhost} onClick={() => setKeys(new Set())}>
          Clear
        </button>
      </div>
      {cards.length === 0 ? (
        <div className={styles.empty}>There is nothing on this server that can be transferred yet.</div>
      ) : (
        <div className={rs.groups}>
          {cards.map((c) => {
            const usable = c.entries.filter((e) => !e.problem);
            const chosen = usable.filter((e) => keys.has(e.key)).length;
            const all = usable.length > 0 && chosen === usable.length;
            return (
              <fieldset key={c.title} className={rs.group}>
                <legend className={rs.legend}>{c.title}</legend>
                {usable.length > 1 && (
                  <label className={rs.option}>
                    <input
                      type="checkbox"
                      checked={all}
                      ref={(el) => {
                        if (el) el.indeterminate = chosen > 0 && !all;
                      }}
                      onChange={(e) => setMany(c.entries, e.target.checked)}
                    />
                    <span>All {usable.length}</span>
                  </label>
                )}
                {c.hint && <div className={`${styles.muted} ${rs.small}`}>{c.hint}</div>}
                <div className={rs.items}>
                  {c.entries.map((e) => (
                    <label key={e.key} className={rs.item}>
                      <input
                        type="checkbox"
                        checked={keys.has(e.key)}
                        disabled={!!e.problem}
                        onChange={(ev) => toggle(e, ev.target.checked)}
                      />
                      <span>
                        <span className={rs.itemLabel}>{e.label}</span>
                        {e.detail && <span className={rs.itemDetail}>{e.detail}</span>}
                        {e.problem && <span className={rs.itemWarn}>{e.problem}</span>}
                        {!e.problem && keys.has(e.key) && (e.hints ?? []).length > 0 && (
                          <span className={rs.itemDetail}>
                            Uses {(e.hints ?? []).map((h) => h.split(":")[1]).join(", ")} (ticked below; untick it if not)
                          </span>
                        )}
                      </span>
                    </label>
                  ))}
                </div>
              </fieldset>
            );
          })}
        </div>
      )}
      <p className={`${styles.muted} ${rs.small}`}>
        Not offered yet: cron jobs, Drive files and one-click installs. Apps keep running here; this copies them.
      </p>
      {error && (
        <div role="alert" className={styles.error}>
          {error}
        </div>
      )}
      <div className={`${rs.footer} ${rs.sticky}`}>
        <span className={styles.muted}>{count} selected</span>
        <Link className={styles.btnGhost} href="/networks">
          Cancel
        </Link>
        <button type="button" className={styles.btn} disabled={count === 0 || pending} onClick={onNext} aria-busy={pending}>
          {pending ? `Asking ${target}…` : `Check with ${target}`}
        </button>
      </div>
    </div>
  );
}
