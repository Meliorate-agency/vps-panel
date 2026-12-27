import Link from "next/link";
import { agent } from "@/lib/agent";
import Table from "@/components/Table/Table";
import styles from "@/components/page.module.css";
import { runBackupAction } from "@/server-actions/backups";
import { when } from "@/lib/backups";
import { needsTotp } from "@/lib/confirmUser";
import { getPanelTimezone } from "@/lib/audit";
import BackupRunner from "./BackupRunner";
import OffsiteSection from "./OffsiteSection";
import PasswordNotice from "./PasswordNotice";
import ScheduleSection from "./ScheduleSection";
import { requireSession } from "@/lib/auth";

export const dynamic = "force-dynamic";

export default async function BackupsPage() {
  const s = await requireSession();
  const [backups, status] = await Promise.all([
    agent.backups.list().catch(() => null),
    agent.backups.status().catch(() => null),
  ]);
  const canManage = s.role === "admin";
  const totpRequired = needsTotp(s.userId);
  const timeZone = status?.time_zone ?? getPanelTimezone();
  return (
    <div>
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>Backups</h1>
          <div className={styles.subtitle}>
            Encrypted copies of this server&apos;s files and databases, for getting things back.
          </div>
        </div>
        <div className={styles.actions}>
          <BackupRunner action={runBackupAction} />
        </div>
      </div>

      <div className={styles.muted} style={{ fontSize: 13, marginBottom: 12 }}>
        Each backup holds the apps, the static website folders, Drive, mailboxes and their DKIM keys, the
        panel&apos;s settings and a dump of every database.
        Older ones are thinned out on their own{status?.enabled ? "" : " (7 daily, 4 weekly, 6 monthly are kept)"}.
        To move the whole server to another one, use <Link href="/server-snapshots">Server snapshots</Link>.
      </div>

      <div
        style={{
          marginBottom: 16,
          padding: "10px 12px",
          background: "rgba(255, 196, 0, 0.08)",
          border: "1px solid rgba(255, 196, 0, 0.28)",
          borderRadius: 6,
          fontSize: 13,
        }}
      >
        <strong>Keep a copy of the backup password off this server.</strong> Every backup is
        encrypted with one password, and it is stored only here: as{" "}
        <span className={styles.code}>RESTIC_PASSWORD</span> in{" "}
        <span className={styles.code}>/etc/vps-panel/.env</span>, in{" "}
        <span className={styles.code}>/etc/vps-panel/backup.key</span>, and inside the
        encrypted backups themselves. If this server is lost, nobody can open the backups
        without a copy kept somewhere else, such as your password manager. As root on the
        server: <span className={styles.code}>grep ^RESTIC_PASSWORD= /etc/vps-panel/.env</span>
        {canManage && <PasswordNotice offsite={!!status?.offsite.enabled} totpRequired={totpRequired} />}
      </div>

      {status ? (
        <>
          <ScheduleSection
            key={[status.enabled, status.every, status.time, status.weekday, status.keep].join()}
            status={status}
            canManage={canManage}
          />
          {status.offsite.available && (
            <OffsiteSection
              offsite={status.offsite}
              timeZone={timeZone}
              canManage={canManage}
              totpRequired={totpRequired}
            />
          )}
        </>
      ) : (
        <div role="alert" className={styles.error}>
          The settings for automatic backups could not be read. Reload the page in a moment.
        </div>
      )}

      {!backups ? (
        <div role="alert" className={styles.error}>
          The backups could not be read, so this page cannot say which ones exist. Reload it in a
          moment. If this stays, check that the backup password in the panel&apos;s settings file is
          the one the backups were made with.
        </div>
      ) : (
        <Table
          columns={[
            { key: "id", label: "Backup" },
            { key: "time", label: "When" },
            { key: "paths", label: "Paths" },
            { key: "host", label: "Host", width: "150px" },
          ]}
          rows={backups.map((s) => ({
            id: <span className={styles.code}>{s.id}</span>,
            time: (
              <span className={styles.muted}>
                {when(s.time, timeZone)}
                {s.incomplete && " (without a complete copy of the databases)"}
              </span>
            ),
            paths: <span className={styles.code}>{s.paths.join(", ")}</span>,
            host: s.hostname,
          }))}
          empty="No backups yet. Click 'Run backup now' to make one."
        />
      )}
    </div>
  );
}
