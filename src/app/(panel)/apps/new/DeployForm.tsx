"use client";

import Link from "next/link";
import { useRouter } from "next/navigation";
import { useActionState, useEffect, useRef, useState } from "react";
import TaskProgress from "@/components/TaskProgress/TaskProgress";
import EnvFilesEditor from "../[name]/EnvFilesEditor";
import styles from "@/components/page.module.css";
import { APP_NAME_PATTERN } from "../appName";

type Result = { ok: true; data?: { taskId: string } } | { ok: false; error: string };

type PortSite = { domain: string; upstream_port: number };

type SourceState = "missing" | "empty" | "populated" | null;

type Props = {
  action: (prev: Result | null, fd: FormData) => Promise<Result>;
  portSites: PortSite[];
  checkSourceState: (name: string) => Promise<SourceState>;
  sourceMethod?: "github" | "manual";
  rootKeypairs?: string[];
  lockedName?: string;
  initialRepoUrl?: string;
};

const APPS_BASE_DIR = "/srv/apps";

function slotKey(s: PortSite | null | undefined): string {
  return s ? `${s.domain}|${s.upstream_port}` : "";
}

export default function DeployForm({
  action,
  checkSourceState,
  portSites,
  sourceMethod = "manual",
  rootKeypairs = [],
  lockedName,
  initialRepoUrl = "",
}: Props) {
  const router = useRouter();
  const [state, formAction, pending] = useActionState<Result | null, FormData>(action, null);
  const [name, setName] = useState(lockedName ?? "");
  const [sourceState, setSourceState] = useState<SourceState>(null);
  const [sourceChecking, setSourceChecking] = useState(false);
  const lastStepRef = useRef<string>("deploy");
  const [pickedSlotKey, setPickedSlotKey] = useState<string>(
    slotKey(portSites[0]),
  );
  const pickedSlot =
    portSites.find((s) => slotKey(s) === pickedSlotKey) ?? portSites[0] ?? null;
  const [repoUrl, setRepoUrl] = useState(initialRepoUrl);
  const [execStart, setExecStart] = useState("");
  const sourceDir = name ? `${APPS_BASE_DIR}/${name}` : `${APPS_BASE_DIR}/<app-name>`;
  const nameLocked = !!lockedName;

  const formRef = useRef<HTMLFormElement>(null);
  const selectRef = useRef<HTMLSelectElement>(null);
  const nameRef = useRef<HTMLInputElement>(null);
  const repoUrlRef = useRef<HTMLInputElement>(null);
  const execStartRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const form = formRef.current;
    if (!form) return;
    const onReset = () => {
      queueMicrotask(() => {
        if (selectRef.current) selectRef.current.value = pickedSlotKey;
        if (nameRef.current) nameRef.current.value = name;
        if (repoUrlRef.current) repoUrlRef.current.value = repoUrl;
        if (execStartRef.current) execStartRef.current.value = execStart;
      });
    };
    form.addEventListener("reset", onReset);
    return () => form.removeEventListener("reset", onReset);
  }, [pickedSlotKey, name, repoUrl, execStart]);

  useEffect(() => {
    if (!name || name.length < 2) {
      setSourceState(null);
      setSourceChecking(false);
      return;
    }
    let cancelled = false;
    setSourceChecking(true);
    const t = setTimeout(async () => {
      const result = await checkSourceState(name);
      if (cancelled) return;
      setSourceState(result);
      setSourceChecking(false);
    }, 250);
    return () => {
      cancelled = true;
      clearTimeout(t);
    };
  }, [name, checkSourceState]);

  const reprobeSourceState = async () => {
    if (!name) return;
    setSourceChecking(true);
    const r = await checkSourceState(name);
    setSourceState(r);
    setSourceChecking(false);
  };

  if (portSites.length === 0) {
    return (
      <div className={styles.notice}>
        <p style={{ marginTop: 0 }}>
          You don&apos;t have any port-mode sites yet. The deploy flow attaches
          an app to an existing HTTP routing slot &mdash; create one first.
        </p>
        <p>
          Go to <Link href="/domains" className={styles.code}>/domains</Link>{" "}
          and add a site with{" "}
          <strong>Mode = Reverse proxy to port</strong>. Pick the subdomain
          you want the app served at and any free loopback port (e.g. 3001).
          Then come back here to deploy.
        </p>
      </div>
    );
  }

  return (
    <form action={formAction} ref={formRef}>
      <input type="hidden" name="source_dir" value={name ? `${APPS_BASE_DIR}/${name}` : ""} />

      <input type="hidden" name="subdomain" value={pickedSlot?.domain ?? ""} />
      <input
        type="hidden"
        name="port"
        value={pickedSlot ? String(pickedSlot.upstream_port) : ""}
      />

      <div className={styles.formRow}>
        <label className={styles.field}>
          App name
          <input
            ref={nameRef}
            name="name"
            className={styles.input}
            required
            pattern={APP_NAME_PATTERN}
            placeholder="myapp"
            value={name}
            readOnly={nameLocked}
            onChange={(e) => {
              if (nameLocked) return;
              setName(
                e.target.value
                  .toLowerCase()
                  .replace(/[^a-z0-9-]/g, "")
                  .slice(0, 32),
              );
            }}
            autoComplete="off"
            style={
              nameLocked
                ? { background: "var(--bg-elev-2)", cursor: "not-allowed" }
                : undefined
            }
            title={nameLocked ? "Name is fixed by the existing folder under /srv/apps/" : undefined}
          />
          {nameLocked && (
            <span className={styles.muted} style={{ fontSize: 12, marginTop: 4 }}>
              Locked — bound to the existing folder{" "}
              <span className={styles.code}>{`${APPS_BASE_DIR}/${name}`}</span>.
            </span>
          )}
        </label>
        <label className={styles.field}>
          Routing slot (from /domains)
          <select
            ref={selectRef}
            className={styles.select}
            required
            value={pickedSlotKey}
            onChange={(e) => setPickedSlotKey(e.target.value)}
          >
            {portSites.map((s) => (
              <option
                key={`${s.domain}:${s.upstream_port}`}
                value={`${s.domain}|${s.upstream_port}`}
              >
                {s.domain} → 127.0.0.1:{s.upstream_port}
              </option>
            ))}
          </select>
          {portSites.length === 0 && (
            <span className={styles.error} style={{ fontSize: 12, marginTop: 4 }}>
              No free routing slot - add a port-mode site on /domains first.
            </span>
          )}
          <span className={styles.muted} style={{ fontSize: 12, marginTop: 4 }}>
            Manage these under{" "}
            <Link href="/domains" className={styles.code}>
              /domains
            </Link>
            . Slots already bound to another app or a quick-install service
            are not listed. The agent will skip nginx vhost creation — the site already
            handles HTTP routing — and inject{" "}
            <span className={styles.code}>PORT={pickedSlot?.upstream_port ?? "?"}</span>{" "}
            into the systemd unit so{" "}
            <span className={styles.code}>app.listen(process.env.PORT)</span>{" "}
            lands on this slot.
          </span>
        </label>
      </div>

      <div className={styles.formRow}>
        <label className={styles.field}>
          Source folder
          <div
            className={styles.input}
            aria-readonly
            style={{
              display: "flex",
              alignItems: "center",
              gap: 0,
              padding: 0,
              overflow: "hidden",
            }}
          >
            <span
              className={styles.muted}
              style={{
                padding: "8px 4px 8px 10px",
                background: "rgba(255,255,255,0.04)",
                userSelect: "none",
                fontFamily: "var(--font-mono, ui-monospace, monospace)",
                fontSize: 13,
              }}
            >
              {APPS_BASE_DIR}/
            </span>
            <span
              style={{
                flex: 1,
                padding: "8px 10px",
                fontFamily: "var(--font-mono, ui-monospace, monospace)",
                fontSize: 13,
                color: name ? "inherit" : "var(--text-dim)",
              }}
            >
              {name || "<app-name>"}
            </span>
          </div>
          <span className={styles.muted} style={{ fontSize: 12, marginTop: 4 }}>
            Always derived from the app name. The agent creates this directory
            and owns it as <span className={styles.code}>apps:apps</span>.
          </span>
        </label>
        <label className={styles.field}>
          Runtime
          <select name="runtime" className={styles.select} defaultValue="node">
            <option value="node">Node 20 LTS</option>
          </select>
        </label>
        <label className={styles.field}>
          Exec start (optional)
          <input
            ref={execStartRef}
            name="exec_start"
            className={styles.input}
            placeholder="/usr/bin/npm start"
            value={execStart}
            onChange={(e) => setExecStart(e.target.value)}
          />
          <span className={styles.muted} style={{ fontSize: 12, marginTop: 4 }}>
            The command that starts the app from inside{" "}
            <span className={styles.code}>{sourceDir}</span>. Leave it empty for a
            standard Node app: a new app gets{" "}
            <span className={styles.code}>/usr/bin/npm start</span> (the{" "}
            <span className={styles.code}>start</span> script in your{" "}
            <span className={styles.code}>package.json</span>), and an app that was
            deployed before keeps its own command. Example of another one:{" "}
            <span className={styles.code}>/usr/bin/node dist/server.js</span>.
          </span>
        </label>
      </div>

      {sourceMethod === "github" && (
        <label className={styles.field} style={{ marginBottom: 12 }}>
          Repository URL
          <input
            ref={repoUrlRef}
            name="repo_url"
            className={styles.input}
            type="text"
            placeholder={
              rootKeypairs[0]
                ? `git@${rootKeypairs[0]}:owner/repo.git`
                : "https://github.com/owner/repo.git"
            }
            value={repoUrl}
            onChange={(e) => setRepoUrl(e.target.value)}
            required
            autoComplete="off"
          />
          <div
            className={styles.muted}
            style={{ fontSize: 12, marginTop: 6, lineHeight: 1.55 }}
          >
            <div style={{ marginBottom: 4 }}>
              <strong>Public repo:</strong>{" "}
              <span className={styles.code}>https://github.com/owner/repo.git</span>{" "}
              — no keypair needed.
            </div>
            <div style={{ marginBottom: 4 }}>
              <strong>Private repo:</strong>{" "}
              <span className={styles.code}>git@&lt;alias&gt;:owner/repo.git</span>{" "}
              where <span className={styles.code}>&lt;alias&gt;</span> is a
              keypair name from{" "}
              <Link href="/ssh-keys" className={styles.code}>/ssh-keys</Link>{" "}
              under the <strong>root</strong> user section (the agent runs git
              as root). Add the matching{" "}
              <span className={styles.code}>.pub</span> as a Deploy Key on the
              GitHub repo first.
            </div>
            {rootKeypairs.length > 0 ? (
              <div style={{ marginTop: 8 }}>
                <span style={{ marginRight: 6 }}>Available aliases on root:</span>
                {rootKeypairs.map((name) => (
                  <button
                    key={name}
                    type="button"
                    onClick={() =>
                      setRepoUrl((prev) => {
                        const m = prev.match(/^git@[^:]+:(.*)$/);
                        const tail = m ? m[1] : "owner/repo.git";
                        return `git@${name}:${tail}`;
                      })
                    }
                    className={styles.code}
                    style={{
                      marginRight: 6,
                      marginBottom: 4,
                      background: "var(--bg-elev-2)",
                      border: "1px solid var(--border)",
                      borderRadius: 4,
                      padding: "2px 8px",
                      fontFamily: "var(--mono)",
                      fontSize: 11,
                      cursor: "pointer",
                      color: "var(--accent)",
                    }}
                    title={`Build URL using git@${name}:…`}
                  >
                    {name}
                  </button>
                ))}
              </div>
            ) : (
              <div style={{ marginTop: 8 }}>
                No deploy keypairs registered on root yet. Generate one at{" "}
                <Link href="/ssh-keys" className={styles.code}>/ssh-keys</Link>{" "}
                (user = root), add its public key to your GitHub repo&apos;s
                Deploy Keys, then come back here.
              </div>
            )}
            <div style={{ marginTop: 8 }}>
              The agent clones into{" "}
              <span className={styles.code}>{sourceDir}</span>, runs{" "}
              <span className={styles.code}>npm ci</span> (or{" "}
              <span className={styles.code}>npm install</span>), then starts
              the unit — streamed live to the task log below.
            </div>
          </div>
        </label>
      )}

      {name && sourceState === "populated" && (
        <div style={{ marginBottom: 16 }}>
          <div style={{ fontSize: 13, fontWeight: 600, marginBottom: 8 }}>
            Project env files
          </div>
          <EnvFilesEditor name={name} preDeploy />
        </div>
      )}

      <input type="hidden" name="issue_ssl" value="" />
      <input type="hidden" name="skip_dns_check" value="on" />

      {state?.ok === false && <div className={styles.error}>{state.error}</div>}

      {name && sourceState !== "populated" && !sourceChecking && (
        <div className={styles.muted} style={{ fontSize: 12, marginBottom: 10 }}>
          {sourceMethod === "github" ? (
            <>
              <strong>Deploy is locked</strong> — source folder{" "}
              <span className={styles.code}>{sourceDir}</span>{" "}
              {sourceState === "missing"
                ? "doesn't exist yet"
                : "is empty"}
              . Click <strong>Pull</strong> first to clone the repo, then
              Deploy will unlock.
            </>
          ) : (
            <>
              <strong>Deploy is locked</strong> — source folder{" "}
              <span className={styles.code}>{sourceDir}</span>{" "}
              {sourceState === "missing" ? "doesn't exist yet" : "is empty"}.
              Place your code there (e.g.{" "}
              <span className={styles.code}>rsync</span>,{" "}
              <span className={styles.code}>git clone</span>, or upload) and
              Deploy will unlock.
            </>
          )}
        </div>
      )}

      <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
        {sourceMethod === "github" && (
          <button
            type="submit"
            name="step"
            value="pull"
            className={styles.btnGhost}
            disabled={pending}
            onClick={() => { lastStepRef.current = "pull"; }}
            title="Run git clone / git pull only"
          >
            {pending ? "..." : "Pull"}
          </button>
        )}
        <button
          type="submit"
          name="step"
          value="install"
          className={styles.btnGhost}
          disabled={pending}
          onClick={() => { lastStepRef.current = "install"; }}
          title="Run npm install / npm ci only"
        >
          {pending ? "..." : "Install"}
        </button>
        <button
          type="submit"
          name="step"
          value="build"
          className={styles.btnGhost}
          disabled={pending}
          onClick={() => { lastStepRef.current = "build"; }}
          title="Run npm run build (skipped if no build script)"
        >
          {pending ? "..." : "Build"}
        </button>
        <button
          type="submit"
          name="step"
          value="deploy"
          className={styles.btn}
          disabled={pending || sourceState !== "populated"}
          onClick={() => { lastStepRef.current = "deploy"; }}
          title={
            sourceState !== "populated"
              ? `Source folder ${sourceDir} is ${sourceState ?? "unknown"} — pull or stage code first`
              : "Write systemd unit + start the app"
          }
        >
          {pending ? "..." : "Deploy"}
        </button>
      </div>

      {state?.ok && state.data?.taskId && (
        <TaskProgress
          key={state.data.taskId}
          taskId={state.data.taskId}
          onComplete={(s) => {
            if (s === "succeeded") {
              reprobeSourceState();
            }
            if (
              s === "succeeded" &&
              (lastStepRef.current === "deploy" || lastStepRef.current === "all")
            ) {
              router.push("/apps");
              router.refresh();
            }
          }}
        />
      )}
    </form>
  );
}
