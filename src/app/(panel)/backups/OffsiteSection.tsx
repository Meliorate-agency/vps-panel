"use client";

import { useState, useTransition } from "react";
import ConfirmDialog from "@/components/ConfirmDialog/ConfirmDialog";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import styles from "@/components/page.module.css";
import type { BackupPlace, BackupStatus } from "@/lib/agent";
import { when } from "@/lib/backups";
import { saveOffsiteAction, testOffsiteAction, turnOffOffsiteAction } from "@/server-actions/backups";
import PasswordDialog from "./PasswordDialog";
import local from "./backups.module.css";

type Offsite = BackupStatus["offsite"];

function State({ o, timeZone }: { o: Offsite; timeZone: string }) {
  return (
    <dl className={local.facts}>
      <div className={local.fact}>
        <dt>Copied to</dt>
        <dd>
          {o.address}, bucket {o.bucket}, folder {o.folder}
        </dd>
      </div>
      <div className={local.fact}>
        <dt>Newest copy</dt>
        <dd>
          {o.copied_at && o.backup_at ? (
            <>
              The backup of {when(o.backup_at, timeZone)}{" "}
              <StatusBadge text="Copied outside the server" tone="ok" />
            </>
          ) : (
            "No backup has been copied yet."
          )}
        </dd>
      </div>
      {(o.copying || o.waiting) && (
        <div className={local.fact}>
          <dt>Now</dt>
          <dd>
            {o.copying
              ? "Copying the newest backup. The first copy can take long, and the server can be used meanwhile."
              : o.retry_at
                ? `Tries again ${when(o.retry_at, timeZone)}.`
                : "The newest backup is copied in a moment."}
          </dd>
        </div>
      )}
      {o.error && o.error_at && (
        <div className={local.fact}>
          <dt>Last problem</dt>
          <dd className={local.problem}>
            {when(o.error_at, timeZone)}: {o.error}
          </dd>
        </div>
      )}
    </dl>
  );
}

export default function OffsiteSection({
  offsite,
  timeZone,
  canManage,
  totpRequired,
}: {
  offsite: Offsite;
  timeZone: string;
  canManage: boolean;
  totpRequired: boolean;
}) {
  const [editing, setEditing] = useState(false);
  const [turnOff, setTurnOff] = useState(false);
  const [keepSafe, setKeepSafe] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [doing, setDoing] = useState<"test" | "save" | "off" | null>(null);
  const [pending, start] = useTransition();
  const [place, setPlace] = useState<BackupPlace>({
    address: offsite.address,
    bucket: offsite.bucket,
    folder: offsite.folder,
    region: offsite.region,
    access_key: "",
    secret_key: "",
  });

  const field = (key: keyof BackupPlace) => ({
    className: styles.input,
    value: place[key],
    disabled: pending,
    autoComplete: "off",
    autoCapitalize: "off",
    spellCheck: false,
    onChange: (e: React.ChangeEvent<HTMLInputElement>) => setPlace({ ...place, [key]: e.target.value }),
  });

  const run = (what: "test" | "save" | "off") =>
    start(async () => {
      setDoing(what);
      setNote(null);
      setError(null);
      const r =
        what === "test"
          ? await testOffsiteAction(place)
          : what === "save"
            ? await saveOffsiteAction(place)
            : await turnOffOffsiteAction();
      setTurnOff(false);
      if (!r.ok) {
        setError(r.error);
      } else if (what === "test") {
        setNote("The connection works, and this server may write there.");
      } else {
        setPlace({ ...place, access_key: "", secret_key: "" });
        setEditing(false);
        if (what === "save" && !offsite.enabled) setKeepSafe(true);
      }
    });

  const savedKey = offsite.enabled ? "Saved. Leave empty to keep it" : "";
  return (
    <div className={`${styles.section} ${local.area}`}>
      <h2 className={styles.sectionTitle}>Copy outside this server</h2>
      <p className={local.hint}>
        {offsite.enabled
          ? "After every complete backup the newest one is copied, still encrypted, to your storage."
          : "Backups are stored on this server, so they are lost with it. If you want, the panel also copies them, still encrypted, to storage you rent somewhere else. Any provider that offers S3 storage works."}
      </p>
      {offsite.enabled && !editing && <State o={offsite} timeZone={timeZone} />}
      {editing && (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            run("save");
          }}
        >
          <div className={styles.formRow}>
            <label className={styles.field}>
              Address of the storage
              <input {...field("address")} required placeholder="https://s3.example.com" inputMode="url" />
            </label>
            <label className={styles.field}>
              Bucket
              <input {...field("bucket")} required placeholder="my-backups" />
            </label>
            <label className={styles.field}>
              Folder in the bucket, only for this server
              <input {...field("folder")} required />
            </label>
            <label className={styles.field}>
              Region, if your provider names one
              <input {...field("region")} placeholder="eu-central-1" />
            </label>
            <label className={styles.field}>
              Access key
              <input {...field("access_key")} type="password" required={!offsite.enabled} placeholder={savedKey} />
            </label>
            <label className={styles.field}>
              Secret key
              <input {...field("secret_key")} type="password" required={!offsite.enabled} placeholder={savedKey} />
            </label>
          </div>
          <p className={local.hint}>
            Create the bucket at your provider first, with a key that may read, write and delete in it. The keys are
            stored on this server for its administrator only and are never shown again.
          </p>
          {note && (
            <div role="status" className={styles.notice}>
              {note}
            </div>
          )}
          {error && (
            <div role="alert" className={styles.error}>
              {error}
            </div>
          )}
          <div className={local.buttons}>
            <button type="submit" className={styles.btn} disabled={pending}>
              {pending && doing === "save" ? "Connecting..." : offsite.enabled ? "Save" : "Save and turn on"}
            </button>
            <button type="button" className={styles.btnGhost} disabled={pending} onClick={() => run("test")}>
              {pending && doing === "test" ? "Testing..." : "Test connection"}
            </button>
            <button
              type="button"
              className={styles.btnGhost}
              disabled={pending}
              onClick={() => {
                setEditing(false);
                setNote(null);
                setError(null);
              }}
            >
              Cancel
            </button>
          </div>
        </form>
      )}
      {!editing && error && (
        <div role="alert" className={styles.error}>
          {error}
        </div>
      )}
      {!editing && canManage && (
        <div className={local.buttons}>
          <button type="button" className={styles.btnGhost} onClick={() => setEditing(true)}>
            {offsite.enabled ? "Change" : "Set up a copy"}
          </button>
          {offsite.enabled && (
            <button type="button" className={styles.btnGhost} onClick={() => setTurnOff(true)}>
              Turn off
            </button>
          )}
        </div>
      )}
      <ConfirmDialog
        open={turnOff}
        title="Turn off the copy?"
        confirmLabel={pending ? "Turning off..." : "Turn off"}
        pending={pending}
        onConfirm={() => run("off")}
        onCancel={() => setTurnOff(false)}
      >
        <p>
          New backups stay only on this server. The panel forgets the address and the keys. What is already in your
          storage stays there until you delete it yourself.
        </p>
      </ConfirmDialog>
      {keepSafe && <PasswordDialog offsite totpRequired={totpRequired} onClose={() => setKeepSafe(false)} />}
    </div>
  );
}
