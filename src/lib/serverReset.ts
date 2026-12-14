export type ResetPlan = {
  cron_jobs: string[];
  apps: string[];
  apps_wipe_data: boolean;
  sites: string[];
  mail_aliases: number[];
  mailboxes: string[];
  dns_zones: string[];
  mariadb_databases: string[];
  mariadb_users: { user: string; host: string | null }[];
  pg_databases: string[];
  pg_roles: string[];
  ssh_keys: { user: string; fingerprint: string }[];
  system_users: string[];
  quick_installs: string[];
  docker_prune: boolean;
  server_snapshots: string[];
  backups: boolean;
  drive: boolean;
  trash: boolean;
};

export type ResetItem = { id: string; label: string; detail?: string; warn?: string };

export type ResetGroup = {
  key: ResetListKey;
  title: string;
  hint: string;
  items: ResetItem[];
  error?: string;
};

export type ResetListKey =
  | "cron_jobs"
  | "apps"
  | "sites"
  | "mail_aliases"
  | "mailboxes"
  | "dns_zones"
  | "mariadb_databases"
  | "mariadb_users"
  | "pg_databases"
  | "pg_roles"
  | "ssh_keys"
  | "system_users"
  | "quick_installs"
  | "server_snapshots";

export type ResetFlagKey = "docker_prune" | "backups" | "drive" | "trash";

export type ResetFlag = { key: ResetFlagKey; title: string; hint: string };

export type ResetInventory = {
  groups: ResetGroup[];
  flags: ResetFlag[];
  confirmPhrase: string;
  totpRequired: boolean;
  notOffered: string[];
};

export type ResetSelection = {
  lists: Partial<Record<ResetListKey, string[]>>;
  flags: Partial<Record<ResetFlagKey, boolean>>;
  appsWipeData: boolean;
};

export const MARIADB_RESERVED_USERS = [
  "",
  "root",
  "mariadb.sys",
  "mysql",
  "sys",
  "debian-sys-maint",
  "pdns",
  "mail",
  "panel",
];
export const MARIADB_RESERVED_DBS = [
  "information_schema",
  "performance_schema",
  "mysql",
  "sys",
  "pdns",
  "mail",
  "panel",
];
export const PG_RESERVED_ROLES = ["", "postgres", "rdsadmin"];
export const PG_RESERVED_DBS = ["postgres", "template0", "template1"];
export const UNINSTALL_REFUSED: Record<string, string> = {
  mariadb: "the panel keeps its mail and DNS data in MariaDB",
  nginx: "the panel itself is served by nginx",
};

const LIST_KEYS: ResetListKey[] = [
  "cron_jobs",
  "apps",
  "sites",
  "mail_aliases",
  "mailboxes",
  "dns_zones",
  "mariadb_databases",
  "mariadb_users",
  "pg_databases",
  "pg_roles",
  "ssh_keys",
  "system_users",
  "quick_installs",
  "server_snapshots",
];
const FLAG_KEYS: ResetFlagKey[] = ["docker_prune", "backups", "drive", "trash"];

export function selectionCount(sel: ResetSelection): number {
  let n = 0;
  for (const k of LIST_KEYS) n += sel.lists[k]?.length ?? 0;
  for (const k of FLAG_KEYS) if (sel.flags[k]) n += 1;
  return n;
}

function splitPair(id: string): [string, string] | null {
  const at = id.indexOf("\u0000");
  if (at < 0) return null;
  return [id.slice(0, at), id.slice(at + 1)];
}

export function pairId(a: string, b: string): string {
  return `${a}\u0000${b}`;
}

export function planFromSelection(sel: ResetSelection, inv: ResetInventory): ResetPlan | string {
  const offered = new Map<ResetListKey, Set<string>>();
  for (const g of inv.groups) offered.set(g.key, new Set(g.items.map((i) => i.id)));
  const pick = (k: ResetListKey): string[] => {
    const allowed = offered.get(k) ?? new Set<string>();
    return Array.from(new Set(sel.lists[k] ?? [])).filter((id) => allowed.has(id));
  };
  for (const k of LIST_KEYS) {
    const asked = sel.lists[k] ?? [];
    if (asked.length !== pick(k).length) return "The selection changed on the server. Reload the list and choose again.";
  }
  const pairs = (k: ResetListKey) =>
    pick(k)
      .map(splitPair)
      .filter((p): p is [string, string] => p !== null);
  const plan: ResetPlan = {
    cron_jobs: pick("cron_jobs"),
    apps: pick("apps"),
    apps_wipe_data: sel.appsWipeData,
    sites: pick("sites"),
    mail_aliases: pick("mail_aliases").map(Number).filter((n) => Number.isInteger(n) && n >= 0),
    mailboxes: pick("mailboxes"),
    dns_zones: pick("dns_zones"),
    mariadb_databases: pick("mariadb_databases"),
    mariadb_users: pairs("mariadb_users").map(([user, host]) => ({ user, host: host || null })),
    pg_databases: pick("pg_databases"),
    pg_roles: pick("pg_roles"),
    ssh_keys: pairs("ssh_keys").map(([user, fingerprint]) => ({ user, fingerprint })),
    system_users: pick("system_users"),
    quick_installs: pick("quick_installs").filter((s) => !(s in UNINSTALL_REFUSED)),
    docker_prune: !!sel.flags.docker_prune,
    server_snapshots: pick("server_snapshots"),
    backups: !!sel.flags.backups,
    drive: !!sel.flags.drive,
    trash: !!sel.flags.trash,
  };
  return plan;
}
