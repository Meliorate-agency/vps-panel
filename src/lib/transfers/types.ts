export const TRANSFER_ID = /^[a-z0-9]{20}$/;
export const REQUEST_TTL_MS = 24 * 3600_000;

export type TransferSelection = {
  apps: string[];
  sites: string[];
  zones: string[];
  postgres: string[];
  mariadb: string[];
  mail: string[];
  ssh_keys: { user: string; fingerprint: string }[];
  keypairs: string[];
  stop_apps: string[];
  keep_stopped: string[];
};

export const EMPTY_SELECTION: TransferSelection = {
  apps: [],
  sites: [],
  zones: [],
  postgres: [],
  mariadb: [],
  mail: [],
  ssh_keys: [],
  keypairs: [],
  stop_apps: [],
  keep_stopped: [],
};

export type TransferInventory = {
  apps: {
    name: string;
    subdomain: string;
    port: number;
    runtime: string;
    source_dir: string;
    postgres_hints: string[];
    mariadb_hints: string[];
    problem: string | null;
  }[];
  sites: { domain: string; mode: string; routes_app: string | null }[];
  zones: string[];
  postgres: { name: string; owner: string | null }[];
  mariadb: { name: string; owner: string | null }[];
  mail: { name: string; mailboxes: string[]; forwarders: number }[];
  ssh_users: { user: string; keys: { fingerprint: string; key_type: string; comment: string }[] }[];
  keypairs: string[];
  errors: string[];
};

export type TransferManifest = {
  kind: string;
  format: number;
  id: string;
  created_at: string;
  panel: { commit: string; dirty: boolean };
  source: { hostname: string; panel_host: string; ipv4: string | null; ipv6: string | null };
  platform: Record<string, unknown>;
  apps: {
    name: string;
    source_dir: string;
    port: number;
    subdomain: string;
    runtime: string;
    repo_url: string;
    folder: string | null;
    keypair: string | null;
    routed_by_site: boolean;
    stop_during_copy: boolean;
    keep_stopped: boolean;
    bytes: number;
    reason: string | null;
    [k: string]: unknown;
  }[];
  sites: { domain: string; mode: string; bytes: number; reason: string | null; [k: string]: unknown }[];
  zones: { name: string; records: number; dnssec: boolean; reason: string | null; [k: string]: unknown }[];
  postgres: { name: string; owner: string; roles: string[]; vector: boolean; bytes: number; reason: string | null }[];
  mariadb: { name: string; accounts: string[]; bytes: number; reason: string | null }[];
  keypairs: { name: string; public_key: string; host_block: string; needed_by: string[]; picked: boolean }[];
  mail: {
    name: string;
    mailboxes: { email: string; quota_mb: number }[];
    forwarders: number;
    dkim: boolean;
    dkim_public: string;
    cert: boolean;
    bytes: number;
    reason: string | null;
  }[];
  ssh_keys: { user: string; fingerprint: string; line: string; key_type: string; comment: string }[];
  folders: string[];
  total_bytes: number;
  warnings: string[];
  sync_since?: number | null;
};

export type ItemCheck = { kind: string; name: string; level: "ok" | "warn" | "block"; message: string; new_port: number | null };
export type TransferCheck = { general: ItemCheck[]; items: ItemCheck[]; can_accept: boolean; free_bytes: number | null };

export type ItemSummary = { kind: string; name: string; detail: string; bytes: number };

export const KIND_LABEL: Record<string, string> = {
  app: "App",
  site: "Site",
  zone: "DNS zone",
  postgres: "PostgreSQL database",
  mariadb: "MariaDB database",
  mail: "Mail domain",
  ssh: "SSH login key",
  keypair: "Key pair",
};

export function sshItemName(k: { user: string; fingerprint: string }): string {
  return `${k.user} ${k.fingerprint}`;
}

export function manifestItems(m: TransferManifest): ItemSummary[] {
  const out: ItemSummary[] = [];
  for (const a of m.apps ?? []) {
    const parts = [a.runtime, a.subdomain, `port ${a.port}`];
    if (a.reason) parts.push(a.reason);
    out.push({ kind: "app", name: a.name, detail: parts.filter(Boolean).join(" · "), bytes: a.bytes ?? 0 });
  }
  for (const s of m.sites ?? []) {
    out.push({ kind: "site", name: s.domain, detail: [s.mode, s.reason].filter(Boolean).join(" · "), bytes: s.bytes ?? 0 });
  }
  for (const z of m.zones ?? []) {
    out.push({ kind: "zone", name: z.name, detail: `${z.records} record(s)${z.dnssec ? ", DNSSEC" : ""}`, bytes: 0 });
  }
  for (const p of m.postgres ?? []) {
    out.push({ kind: "postgres", name: p.name, detail: `roles ${p.roles.join(", ")}${p.vector ? ", pgvector" : ""}`, bytes: p.bytes ?? 0 });
  }
  for (const d of m.mariadb ?? []) {
    out.push({ kind: "mariadb", name: d.name, detail: d.accounts.length ? `accounts ${d.accounts.join(", ")}` : "", bytes: d.bytes ?? 0 });
  }
  for (const d of m.mail ?? []) {
    out.push({
      kind: "mail",
      name: d.name,
      detail: `${d.mailboxes.length} mailbox(es): ${d.mailboxes.map((b) => b.email).join(", ")}; ${d.forwarders} forwarder(s)${d.dkim ? ", DKIM key" : ""}`,
      bytes: d.bytes ?? 0,
    });
  }
  for (const k of m.ssh_keys ?? []) {
    out.push({ kind: "ssh", name: sshItemName(k), detail: `${k.key_type} ${k.comment} for ${k.user}`.trim(), bytes: 0 });
  }
  for (const k of m.keypairs ?? []) {
    out.push({
      kind: "keypair",
      name: k.name,
      detail: k.needed_by.length ? `deploy key of ${k.needed_by.join(", ")}` : "root key pair",
      bytes: 0,
    });
  }
  return out;
}

export function itemKeys(m: TransferManifest): Set<string> {
  return new Set(manifestItems(m).map((i) => `${i.kind}:${i.name}`));
}

export function humanBytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v < 10 && i > 0 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}

export type DomainGroup = {
  domain: string;
  zone: boolean;
  sites: string[];
  apps: string[];
  mail: string | null;
};

function under(host: string, domain: string): boolean {
  const h = host.toLowerCase().replace(/\.$/, "");
  const d = domain.toLowerCase().replace(/\.$/, "");
  return h === d || h.endsWith(`.${d}`);
}

export function groupByDomain(inv: TransferInventory): { groups: DomainGroup[]; otherSites: string[]; otherApps: string[]; otherMail: string[] } {
  const zones = [...inv.zones].sort((a, b) => b.length - a.length);
  const pick = (name: string) => zones.find((z) => under(name, z)) ?? null;
  const groups = new Map<string, DomainGroup>();
  const group = (d: string) => {
    let g = groups.get(d);
    if (!g) {
      g = { domain: d, zone: true, sites: [], apps: [], mail: null };
      groups.set(d, g);
    }
    return g;
  };
  for (const z of inv.zones) group(z);
  const otherSites: string[] = [];
  const otherApps: string[] = [];
  const otherMail: string[] = [];
  for (const s of inv.sites) {
    const z = pick(s.domain);
    if (z) group(z).sites.push(s.domain);
    else otherSites.push(s.domain);
  }
  for (const a of inv.apps) {
    const z = a.subdomain ? pick(a.subdomain) : null;
    if (z) group(z).apps.push(a.name);
    else otherApps.push(a.name);
  }
  for (const m of inv.mail) {
    const z = pick(m.name);
    if (z && z === m.name) group(z).mail = m.name;
    else otherMail.push(m.name);
  }
  return {
    groups: [...groups.values()].sort((a, b) => a.domain.localeCompare(b.domain)),
    otherSites,
    otherApps,
    otherMail,
  };
}

export function selectionCount(s: TransferSelection): number {
  return (
    s.apps.length +
    s.sites.length +
    s.zones.length +
    s.postgres.length +
    s.mariadb.length +
    s.mail.length +
    s.ssh_keys.length +
    s.keypairs.length
  );
}

const NAME = /^[A-Za-z0-9._@:+/=-]{1,255}$/;

export function cleanSelection(raw: unknown): TransferSelection | string {
  if (!raw || typeof raw !== "object") return "Nothing is selected.";
  const r = raw as Record<string, unknown>;
  const list = (k: string): string[] | null => {
    const v = r[k];
    if (v === undefined) return [];
    if (!Array.isArray(v) || v.length > 500 || !v.every((x) => typeof x === "string" && NAME.test(x))) return null;
    return [...new Set(v as string[])];
  };
  const out = { ...EMPTY_SELECTION };
  for (const k of ["apps", "sites", "zones", "postgres", "mariadb", "mail", "keypairs", "stop_apps", "keep_stopped"] as const) {
    const v = list(k);
    if (!v) return `The ${k} list is not valid.`;
    out[k] = v;
  }
  const keys = r.ssh_keys;
  if (keys !== undefined) {
    if (!Array.isArray(keys) || keys.length > 500) return "The SSH key list is not valid.";
    const seen = new Set<string>();
    out.ssh_keys = [];
    for (const k of keys as unknown[]) {
      const o = k as Record<string, unknown>;
      if (!o || typeof o.user !== "string" || typeof o.fingerprint !== "string" || !NAME.test(o.user) || !NAME.test(o.fingerprint)) {
        return "The SSH key list is not valid.";
      }
      const id = `${o.user} ${o.fingerprint}`;
      if (!seen.has(id)) out.ssh_keys.push({ user: o.user, fingerprint: o.fingerprint });
      seen.add(id);
    }
  }
  out.stop_apps = out.stop_apps.filter((a) => out.apps.includes(a));
  out.keep_stopped = out.keep_stopped.filter((a) => out.apps.includes(a));
  if (selectionCount(out) === 0) return "Choose at least one thing to transfer.";
  return out;
}

export type ProgressStage = "packing" | "downloading" | "installing";

export type TransferProgress = { stage: ProgressStage; percent: number | null; line: string; at: number };

export function cleanProgress(v: unknown): TransferProgress | null {
  if (!v || typeof v !== "object") return null;
  const o = v as Record<string, unknown>;
  if (o.stage !== "packing" && o.stage !== "downloading" && o.stage !== "installing") return null;
  const percent = typeof o.percent === "number" && Number.isFinite(o.percent) ? Math.min(100, Math.max(0, Math.round(o.percent))) : null;
  const line = typeof o.line === "string" ? o.line.replace(/[\u0000-\u001f\u007f]/g, " ").trim().slice(0, 200) : "";
  const at = typeof o.at === "number" && Number.isFinite(o.at) ? o.at : Date.now();
  return { stage: o.stage, percent, line, at };
}

export type TransferView = {
  id: string;
  direction: "in" | "out";
  networkId: string;
  networkName: string;
  peerName: string;
  peerUrl: string;
  state: string;
  stateText: string;
  error: string | null;
  createdAt: number;
  updatedAt: number;
  expiresAt: number | null;
  items: ItemSummary[];
  totalBytes: number;
  check: TransferCheck | null;
  results: { key: string; text: string }[];
  skipped: { key: string; text: string }[];
  notes: string[];
  taskId: string | null;
  warnings: string[];
  cutover: CutoverView | null;
  progress: TransferProgress | null;
};

export type DnsChange = { id: number; zone: string; name: string; type: string; from: string; to: string };

export type CutoverState = {
  ipv4: string | null;
  ipv6: string | null;
  ns: string[];
  dns: DnsChange[];
  dnsAt: number | null;
  dnsBackAt: number | null;
  removeTaskId: string | null;
  removeState: string | null;
  removedAt: number | null;
  autoDns: boolean;
  autoDnsAt: number | null;
  autoDnsError: string | null;
  autoDnsTries: number;
  autoDnsTriedAt: number | null;
  nsCheckedAt: number | null;
  nsMoved: string[];
};

export type SyncView = { id: string; state: string; stateText: string; error: string | null; createdAt: number; result: string | null };

export type CutoverView = CutoverState & {
  names: string[];
  zonesMoved: string[];
  mailDomains: string[];
  syncs: SyncView[];
  removable: ItemSummary[];
  notInstalled: number;
};
