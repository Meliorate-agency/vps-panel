import { TRANSFER_ID, type ItemCheck, type TransferCheck, type TransferManifest } from "./types";

export type CleanResults = {
  results: Record<string, string>;
  skipped: Record<string, string>;
  notes: string[];
};

type Obj = Record<string, unknown>;

const CONTROL = /[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/;
const CONTROLS = new RegExp(CONTROL.source, "g");
const MAX_NAME = 300;
const MAX_TEXT = 2000;
const MAX_ITEMS = 2000;

class BadList extends Error {}

function isObj(v: unknown): v is Obj {
  return !!v && typeof v === "object" && !Array.isArray(v);
}

function oneLine(v: string, max: number): string {
  return v.replace(CONTROLS, " ").slice(0, max);
}

function text(v: unknown, max = MAX_TEXT): string {
  if (v === undefined || v === null) return "";
  if (typeof v !== "string") throw new BadList();
  return oneLine(v, max);
}

function textOrNull(v: unknown): string | null {
  return v === undefined || v === null ? null : text(v);
}

function name(v: unknown): string {
  if (typeof v !== "string" || !v || v.length > MAX_NAME || CONTROL.test(v)) throw new BadList();
  return v;
}

function count(v: unknown): number {
  if (v === undefined || v === null) return 0;
  if (typeof v !== "number" || !Number.isFinite(v) || v < 0) throw new BadList();
  return Math.floor(v);
}

function flag(v: unknown): boolean {
  if (v === undefined || v === null) return false;
  if (typeof v !== "boolean") throw new BadList();
  return v;
}

function list(v: unknown): unknown[] {
  if (v === undefined || v === null) return [];
  if (!Array.isArray(v) || v.length > MAX_ITEMS) throw new BadList();
  return v;
}

function objects(v: unknown): Obj[] {
  return list(v).map((x) => {
    if (!isObj(x)) throw new BadList();
    return x;
  });
}

function names(v: unknown): string[] {
  return list(v).map(name);
}

function object(v: unknown): Obj {
  if (v === undefined || v === null) return {};
  if (!isObj(v)) throw new BadList();
  return v;
}

function build(raw: Obj): TransferManifest {
  const source = object(raw.source);
  const panel = object(raw.panel);
  return {
    kind: "vps-panel-transfer",
    format: count(raw.format),
    id: raw.id as string,
    created_at: text(raw.created_at),
    panel: { ...panel, commit: text(panel.commit), dirty: flag(panel.dirty) },
    source: {
      ...source,
      hostname: text(source.hostname),
      panel_host: text(source.panel_host),
      ipv4: textOrNull(source.ipv4),
      ipv6: textOrNull(source.ipv6),
    },
    platform: object(raw.platform),
    apps: objects(raw.apps).map((a) => ({
      ...a,
      name: name(a.name),
      source_dir: text(a.source_dir),
      port: count(a.port),
      subdomain: text(a.subdomain, MAX_NAME),
      runtime: text(a.runtime, MAX_NAME),
      repo_url: text(a.repo_url),
      folder: textOrNull(a.folder),
      keypair: textOrNull(a.keypair),
      routed_by_site: flag(a.routed_by_site),
      stop_during_copy: flag(a.stop_during_copy),
      keep_stopped: flag(a.keep_stopped),
      bytes: count(a.bytes),
      reason: textOrNull(a.reason),
    })),
    sites: objects(raw.sites).map((s) => ({
      ...s,
      domain: name(s.domain),
      mode: text(s.mode, MAX_NAME),
      bytes: count(s.bytes),
      reason: textOrNull(s.reason),
    })),
    zones: objects(raw.zones).map((z) => ({
      ...z,
      name: name(z.name),
      records: count(z.records),
      dnssec: flag(z.dnssec),
      reason: textOrNull(z.reason),
    })),
    postgres: objects(raw.postgres).map((d) => ({
      ...d,
      name: name(d.name),
      owner: text(d.owner, MAX_NAME),
      roles: names(d.roles),
      vector: flag(d.vector),
      bytes: count(d.bytes),
      reason: textOrNull(d.reason),
    })),
    mariadb: objects(raw.mariadb).map((d) => ({
      ...d,
      name: name(d.name),
      accounts: names(d.accounts),
      bytes: count(d.bytes),
      reason: textOrNull(d.reason),
    })),
    keypairs: objects(raw.keypairs).map((k) => ({
      ...k,
      name: name(k.name),
      public_key: typeof k.public_key === "string" ? k.public_key : text(k.public_key),
      host_block: typeof k.host_block === "string" ? k.host_block : text(k.host_block),
      needed_by: names(k.needed_by),
      picked: flag(k.picked),
    })),
    mail: objects(raw.mail).map((d) => ({
      ...d,
      name: name(d.name),
      mailboxes: objects(d.mailboxes).map((b) => {
        const quota = b.quota_mb ?? 0;
        if (typeof quota !== "number" || !Number.isFinite(quota)) throw new BadList();
        return { ...b, email: name(b.email), quota_mb: quota };
      }),
      forwarders: count(d.forwarders),
      dkim: flag(d.dkim),
      dkim_public: typeof d.dkim_public === "string" ? d.dkim_public : text(d.dkim_public),
      cert: flag(d.cert),
      bytes: count(d.bytes),
      reason: textOrNull(d.reason),
    })),
    ssh_keys: objects(raw.ssh_keys).map((k) => ({
      ...k,
      user: name(k.user),
      fingerprint: name(k.fingerprint),
      line: typeof k.line === "string" ? k.line : text(k.line),
      key_type: text(k.key_type, MAX_NAME),
      comment: text(k.comment),
    })),
    folders: list(raw.folders).map((f) => text(f)),
    total_bytes: count(raw.total_bytes),
    warnings: list(raw.warnings).map((w) => text(w)),
    sync_since: raw.sync_since === undefined || raw.sync_since === null ? null : count(raw.sync_since),
  };
}

export function cleanManifest(raw: unknown): TransferManifest | string {
  if (!isObj(raw)) return "no item list";
  if (raw.kind !== "vps-panel-transfer" || typeof raw.id !== "string" || !TRANSFER_ID.test(raw.id)) {
    return "not a transfer item list";
  }
  try {
    return build(raw);
  } catch (e) {
    if (e instanceof BadList) return "malformed item list";
    throw e;
  }
}

function checks(v: unknown): ItemCheck[] {
  if (!Array.isArray(v)) return [];
  return v
    .slice(0, MAX_ITEMS)
    .filter(isObj)
    .filter((c) => typeof c.kind === "string" && typeof c.name === "string" && typeof c.message === "string")
    .map((c) => ({
      kind: oneLine(c.kind as string, MAX_NAME),
      name: oneLine(c.name as string, MAX_NAME),
      level: c.level === "ok" || c.level === "block" ? c.level : "warn",
      message: oneLine(c.message as string, MAX_TEXT),
      new_port: typeof c.new_port === "number" && Number.isInteger(c.new_port) ? c.new_port : null,
    }));
}

export function cleanCheck(raw: unknown): TransferCheck | null {
  if (!isObj(raw) || !Array.isArray(raw.items)) return null;
  return {
    general: checks(raw.general),
    items: checks(raw.items),
    can_accept: raw.can_accept === true,
    free_bytes: typeof raw.free_bytes === "number" && Number.isFinite(raw.free_bytes) ? raw.free_bytes : null,
  };
}

function texts(v: unknown): Record<string, string> {
  if (!isObj(v)) return {};
  const out: [string, string][] = [];
  for (const [k, t] of Object.entries(v).slice(0, MAX_ITEMS * 4)) {
    if (typeof t === "string" && k.length <= 2 * MAX_NAME) out.push([k, oneLine(t, MAX_TEXT)]);
  }
  return Object.fromEntries(out);
}

export function cleanResults(raw: unknown): CleanResults {
  if (!isObj(raw)) return { results: {}, skipped: {}, notes: [] };
  return {
    results: texts(raw.results),
    skipped: texts(raw.skipped),
    notes: Array.isArray(raw.notes)
      ? raw.notes.filter((n): n is string => typeof n === "string").slice(0, 500).map((n) => oneLine(n, MAX_TEXT))
      : [],
  };
}
