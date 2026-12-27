"use server";

import { agent } from "@/lib/agent";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { db } from "@/lib/db";
import { verifyPassword } from "@/lib/crypto";
import { verifyTotp } from "@/lib/totp";
import { checkLogin, markLoginSucceeded, recordLoginAttempt } from "@/lib/rateLimit";
import { getClientIp } from "@/lib/getClientIp";
import { agentErrorMessage } from "@/lib/redirects";
import { config } from "@/lib/config";
import {
  MARIADB_RESERVED_DBS,
  MARIADB_RESERVED_USERS,
  PG_RESERVED_DBS,
  PG_RESERVED_ROLES,
  UNINSTALL_REFUSED,
  pairId,
  planFromSelection,
  selectionCount,
  type ResetFlag,
  type ResetGroup,
  type ResetInventory,
  type ResetItem,
  type ResetListKey,
  type ResetSelection,
} from "@/lib/serverReset";

export type InventoryResult = { ok: true; inventory: ResetInventory } | { ok: false; error: string };
export type StartResetResult = { ok: true; taskId: string } | { ok: false; error: string };

function errText(e: unknown): string {
  return agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
}

async function group(
  key: ResetListKey,
  title: string,
  hint: string,
  load: () => Promise<ResetItem[]>,
): Promise<ResetGroup> {
  try {
    return { key, title, hint, items: await load() };
  } catch (e: unknown) {
    return { key, title, hint, items: [], error: errText(e) };
  }
}

function underDomain(host: string, zone: string): boolean {
  const h = host.toLowerCase().replace(/\.$/, "");
  const z = zone.toLowerCase().replace(/\.$/, "");
  return h === z || h.endsWith(`.${z}`);
}

const FLAGS: ResetFlag[] = [
  {
    key: "docker_prune",
    title: "Docker leftovers",
    hint: "Unused Docker images, stopped containers, unused volumes and the build cache.",
  },
  {
    key: "backups",
    title: "Backups",
    hint: "Every snapshot in the restic backup repository (local or remote). A copy outside the server, if you set one up, stays.",
  },
  { key: "drive", title: "Drive", hint: "Every file and folder in Drive (/srv/drive)." },
  { key: "trash", title: "File trash", hint: "Empty the trash, including deleted mailboxes. Runs last." },
];

async function buildInventory(userId: number): Promise<ResetInventory> {
  const panelHost = config.panelHost || "";
  const [
    cron,
    apps,
    sites,
    aliases,
    mailboxes,
    zones,
    mdbs,
    musers,
    pdbs,
    proles,
    sshKeys,
    sysUsers,
    installs,
    snapshots,
  ] = await Promise.all([
    group("cron_jobs", "Cron jobs", "Scheduled jobs created in the panel.", async () =>
      (await agent.cron.list()).map((j) => ({
        id: j.id,
        label: j.label || j.command,
        detail: `${j.schedule} as ${j.user}`,
      })),
    ),
    group(
      "apps",
      "Apps",
      "Node.js and Docker apps, with their services, vhosts and certificates.",
      async () =>
        (await agent.apps.list())
          .filter((a) => a.kind !== "external")
          .map((a) => ({
            id: a.name,
            label: a.name,
            detail: [a.runtime === "docker" ? a.image || "docker" : "node", a.subdomain].filter(Boolean).join(" · "),
          })),
    ),
    group("sites", "Domains", "Websites, proxies and redirects, with their certificates.", async () =>
      (await agent.sites.list())
        .filter((s) => s.kind === "site" || s.kind === "external")
        .map((s) => ({ id: s.domain, label: s.domain })),
    ),
    group("mail_aliases", "Mail forwarders", "Forwarders and catch-alls.", async () =>
      (await agent.mail.listAliases()).map((a) => ({
        id: String(a.id),
        label: a.source,
        detail: `to ${a.destination}`,
      })),
    ),
    group("mailboxes", "Mailboxes", "Mailboxes and their mail (moved to the trash).", async () =>
      (await agent.mail.listMailboxes()).mailboxes.map((m) => ({ id: m.email, label: m.email })),
    ),
    group("dns_zones", "DNS zones", "Zones served by this server's DNS.", async () =>
      (await agent.dns.listZones()).map((z) => ({
        id: z.name,
        label: z.name,
        detail: `${z.records} records`,
        warn: panelHost && underDomain(panelHost, z.name) ? "the panel's own domain" : undefined,
      })),
    ),
    group("mariadb_databases", "MariaDB databases", "The panel's own mail and DNS databases are not listed.", async () =>
      (await agent.databases.listDatabases())
        .filter((d) => !MARIADB_RESERVED_DBS.includes(d.name.toLowerCase()))
        .map((d) => ({ id: d.name, label: d.name })),
    ),
    group("mariadb_users", "MariaDB users", "System and panel users are not listed.", async () =>
      (await agent.databases.listUsers())
        .filter((u) => !MARIADB_RESERVED_USERS.includes(u.user.toLowerCase()))
        .map((u) => ({ id: pairId(u.user, u.host), label: `${u.user}@${u.host}` })),
    ),
    group("pg_databases", "PostgreSQL databases", "", async () =>
      (await agent.postgres.listDatabases())
        .filter((d) => !PG_RESERVED_DBS.includes(d.name.toLowerCase()))
        .map((d) => ({ id: d.name, label: d.name, detail: `owner ${d.owner}` })),
    ),
    group("pg_roles", "PostgreSQL roles", "", async () =>
      (await agent.postgres.listUsers())
        .filter((r) => !PG_RESERVED_ROLES.includes(r.user.toLowerCase()) && !r.user.startsWith("pg_"))
        .map((r) => ({ id: r.user, label: r.user, detail: r.superuser ? "superuser" : undefined })),
    ),
    group(
      "ssh_keys",
      "SSH keys",
      "Authorized keys. A key whose removal would lock you out of SSH is refused and left in place.",
      async () => {
        const users = await agent.system.users();
        const names = ["root", ...users.filter((u) => u.is_human && !u.reserved).map((u) => u.name)];
        const rows = await Promise.all(
          Array.from(new Set(names)).map(async (user) =>
            (await agent.ssh.list(user))
              .filter((k) => k.authorized)
              .map((k) => ({
                id: pairId(user, k.fingerprint),
                label: k.comment || k.keypair_name || k.fingerprint,
                detail: `${user} · ${k.key_type}`,
              })),
          ),
        );
        return rows.flat();
      },
    ),
    group("system_users", "Linux users", "Removed together with their home folders.", async () =>
      (await agent.system.users())
        .filter((u) => u.is_human && !u.reserved && u.name !== "root")
        .map((u) => ({ id: u.name, label: u.name, detail: `${u.home}${u.sudo ? " · sudo" : ""}` })),
    ),
    group(
      "quick_installs",
      "One-click installs",
      "Uninstalled with their data. Docker is removed last and only once no containers are left.",
      async () =>
        (await agent.quickInstall.list())
          .filter((r) => r.installed && !(r.slug in UNINSTALL_REFUSED))
          .map((r) => ({ id: r.slug, label: r.name })),
    ),
    group("server_snapshots", "Server snapshots", "Snapshot files stored on this server.", async () =>
      (await agent.serverSnapshots.list()).snapshots.map((s) => ({ id: s.name, label: s.name })),
    ),
  ]);

  const hostname = await agent.system
    .hostname()
    .then((h) => h.hostname)
    .catch(() => "");
  const row = db().prepare(`SELECT totp_enabled FROM users WHERE id = ?`).get(userId) as
    | { totp_enabled: number }
    | undefined;
  return {
    groups: [
      apps,
      sites,
      zones,
      mailboxes,
      aliases,
      mdbs,
      musers,
      pdbs,
      proles,
      installs,
      cron,
      sshKeys,
      sysUsers,
      snapshots,
    ],
    flags: FLAGS,
    confirmPhrase: hostname && /^[a-z0-9.-]{1,253}$/i.test(hostname) ? hostname : "RESET SERVER",
    totpRequired: !!row?.totp_enabled,
    notOffered: Object.entries(UNINSTALL_REFUSED).map(
      ([slug, why]) => `${slug === "mariadb" ? "MariaDB" : "nginx"} cannot be uninstalled: ${why}.`,
    ),
  };
}

export async function loadServerResetInventoryAction(): Promise<InventoryResult> {
  const s = await requireAdmin();
  try {
    return { ok: true, inventory: await buildInventory(s.userId) };
  } catch (e: unknown) {
    return { ok: false, error: errText(e) };
  }
}

export async function startServerResetAction(input: {
  selection: ResetSelection;
  password: string;
  totp: string;
  phrase: string;
  acknowledged: boolean;
}): Promise<StartResetResult> {
  const s = await requireAdmin();
  const count = selectionCount(input.selection);
  if (count === 0) return { ok: false, error: "Choose at least one thing to wipe." };
  if (!input.acknowledged) return { ok: false, error: "Confirm that this cannot be undone." };

  const ip = await getClientIp();
  const key = `server-reset:${s.email}`;
  const rate = checkLogin(ip, key);
  if (!rate.allowed) return { ok: false, error: rate.reason };
  const attempt = recordLoginAttempt(ip, key, false);

  const user = db()
    .prepare(`SELECT password_hash, totp_secret, totp_enabled FROM users WHERE id = ?`)
    .get(s.userId) as { password_hash: string; totp_secret: string | null; totp_enabled: number } | undefined;
  if (!user || !(await verifyPassword(user.password_hash, String(input.password ?? "")))) {
    writeAudit({ actorId: s.userId, action: "server.reset", result: "error", message: "wrong password" });
    return { ok: false, error: "The password is wrong." };
  }
  if (user.totp_enabled) {
    const step = user.totp_secret ? verifyTotp(user.totp_secret, String(input.totp ?? "").trim()) : null;
    const fresh =
      step !== null &&
      db()
        .prepare(`UPDATE users SET totp_last_step = ? WHERE id = ? AND totp_last_step < ?`)
        .run(step, s.userId, step).changes === 1;
    if (!fresh) {
      writeAudit({ actorId: s.userId, action: "server.reset", result: "error", message: "bad 2FA code" });
      return {
        ok: false,
        error: step === null ? "The two-factor code is wrong." : "That code was already used - wait for the next one.",
      };
    }
  }

  const inventory = await buildInventory(s.userId);
  if (String(input.phrase ?? "").trim() !== inventory.confirmPhrase) {
    return { ok: false, error: `Type ${inventory.confirmPhrase} exactly to confirm.` };
  }
  markLoginSucceeded(attempt);

  const plan = planFromSelection(input.selection, inventory);
  if (typeof plan === "string") return { ok: false, error: plan };
  const target = Object.entries(plan)
    .filter(([k, v]) => (Array.isArray(v) ? v.length > 0 : v === true && (k !== "apps_wipe_data" || plan.apps.length > 0)))
    .map(([k, v]) => (Array.isArray(v) ? `${k}:${v.length}` : k))
    .join(" ");
  try {
    const { task_id } = await agent.serverReset.start(plan);
    writeAudit({ actorId: s.userId, action: "server.reset", target, request: plan, result: "ok" });
    return { ok: true, taskId: task_id };
  } catch (e: unknown) {
    const msg = errText(e);
    writeAudit({ actorId: s.userId, action: "server.reset", target, request: plan, result: "error", message: msg });
    return { ok: false, error: msg };
  }
}
