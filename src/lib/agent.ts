import "server-only";
import http from "node:http";
import { config } from "./config";
import type { ResetPlan } from "./serverReset";
import type { TransferCheck, TransferInventory, TransferManifest, TransferSelection } from "./transfers/types";

export class AgentError extends Error {
  constructor(public status: number, public body: string) {
    super(`agent ${status}: ${body}`);
  }
}

type RequestOptions = {
  method: string;
  path: string;
  body?: unknown;
  query?: Record<string, string | number | boolean | undefined>;
  timeoutMs?: number;
};

const QUICK_MS = 15_000;
const READ_MS = 60_000;
const STORAGE_MS = 90_000;
const SUBJECT_SEARCH_MS = 280_000;
const IPV6_STATUS_MS = 15_000;
const ZONE_IPV6_MS = 120_000;

function buildPath(p: string, q?: RequestOptions["query"]): string {
  if (!q) return p;
  const params = new URLSearchParams();
  for (const [k, v] of Object.entries(q)) {
    if (v === undefined) continue;
    params.set(k, String(v));
  }
  const qs = params.toString();
  return qs ? `${p}?${qs}` : p;
}

export function agentRequest<T = unknown>(opts: RequestOptions): Promise<T> {
  const data = opts.body === undefined ? null : JSON.stringify(opts.body);
  return new Promise<T>((settle, fail) => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const resolve = (v: T) => {
      clearTimeout(timer);
      settle(v);
    };
    const reject = (e: unknown) => {
      clearTimeout(timer);
      fail(e);
    };
    const req = http.request(
      {
        socketPath: config.agentSocket,
        method: opts.method,
        path: buildPath(opts.path, opts.query),
        headers: {
          "Content-Type": "application/json",
          Accept: "application/json",
          Authorization: `Bearer ${config.agentToken}`,
          ...(data ? { "Content-Length": String(Buffer.byteLength(data)) } : {}),
        },
      },
      (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (c: Buffer) => chunks.push(c));
        res.on("end", () => {
          const body = Buffer.concat(chunks).toString("utf8");
          const status = res.statusCode ?? 500;
          if (status >= 400) {
            reject(new AgentError(status, body));
            return;
          }
          if (!body) {
            resolve(undefined as T);
            return;
          }
          try {
            resolve(JSON.parse(body) as T);
          } catch {
            reject(new AgentError(500, `non-json response: ${body.slice(0, 200)}`));
          }
        });
        res.on("error", reject);
      },
    );
    req.on("error", reject);
    if (opts.timeoutMs) {
      const ms = opts.timeoutMs;
      timer = setTimeout(() => {
        reject(
          new AgentError(
            504,
            `the agent did not answer ${opts.method} ${opts.path} within ${Math.round(ms / 1000)} s`,
          ),
        );
        req.destroy();
      }, ms);
    }
    if (data) req.write(data);
    req.end();
  });
}

export function relayBody(res: http.IncomingMessage, onCancel?: () => void): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>(
    {
      start(controller) {
        res.on("data", (chunk: Buffer) => {
          try {
            controller.enqueue(new Uint8Array(chunk));
          } catch {
            return;
          }
          if ((controller.desiredSize ?? 0) <= 0) res.pause();
        });
        res.on("end", () => {
          try {
            controller.close();
          } catch {
          }
        });
        res.on("error", (e) => {
          try {
            controller.error(e);
          } catch {
          }
        });
      },
      pull() {
        res.resume();
      },
      cancel() {
        res.destroy();
        onCancel?.();
      },
    },
    { highWaterMark: 1024 * 1024, size: (chunk) => chunk.byteLength },
  );
}

export const agent = {
  health: () =>
    agentRequest<{ ok: boolean; version: string; now: string }>({
      method: "GET",
      path: "/health",
      timeoutMs: QUICK_MS,
    }),
  sysinfo: () => agentRequest<SysInfo>({ method: "GET", path: "/sysinfo", timeoutMs: READ_MS }),
  folderSizes: (refresh = false) =>
    agentRequest<FolderSizes>({
      method: "GET",
      path: "/sysinfo/folders",
      query: { refresh: refresh || undefined },
    }),

  apps: {
    list: () => agentRequest<AppRow[]>({ method: "GET", path: "/apps", timeoutMs: READ_MS }),
    get: (name: string) =>
      agentRequest<AppRow>({
        method: "GET",
        path: `/apps/${encodeURIComponent(name)}`,
        timeoutMs: READ_MS,
      }),
    create: (body: CreateApp) => agentRequest<TaskAccepted>({ method: "POST", path: "/apps", body }),
    delete: (name: string, opts?: { wipe?: boolean }) =>
      agentRequest<Ok & { folder_kept?: string | null }>({
        method: "DELETE",
        path: `/apps/${encodeURIComponent(name)}`,
        query: opts?.wipe ? { wipe: "true" } : undefined,
      }),
    start: (name: string) =>
      agentRequest<Ok>({ method: "POST", path: `/apps/${encodeURIComponent(name)}/start` }),
    stop: (name: string) =>
      agentRequest<Ok>({ method: "POST", path: `/apps/${encodeURIComponent(name)}/stop` }),
    restart: (name: string) =>
      agentRequest<Ok>({ method: "POST", path: `/apps/${encodeURIComponent(name)}/restart` }),
    update: (name: string) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: `/apps/${encodeURIComponent(name)}/update`,
      }),
    runCommand: (name: string, command: string, shell: boolean) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: `/apps/${encodeURIComponent(name)}/command`,
        body: { command, shell },
      }),
    patchEnv: (name: string, env: { key: string; value: string }[]) =>
      agentRequest<{ ok: boolean; restarted: boolean }>({
        method: "PATCH",
        path: `/apps/${encodeURIComponent(name)}/env`,
        body: { env },
      }),
    appendAgentEnv: (name: string, key: string, value: string) =>
      agentRequest<{ ok: boolean; key: string; restarted: boolean; backup: string }>({
        method: "POST",
        path: `/apps/${encodeURIComponent(name)}/env/append`,
        body: { key, value },
      }),
    envNames: (name: string) =>
      agentRequest<{ names: string[] }>({
        method: "GET",
        path: `/apps/${encodeURIComponent(name)}/env/names`,
        timeoutMs: READ_MS,
      }),
    replaceAgentEnv: (name: string, key: string, value: string) =>
      agentRequest<{ ok: boolean; key: string; restarted: boolean; backup: string }>({
        method: "POST",
        path: `/apps/${encodeURIComponent(name)}/env/replace`,
        body: { key, value },
      }),
    updateQueue: () =>
      agentRequest<AppUpdateQueue>({ method: "GET", path: "/apps-update-queue", timeoutMs: QUICK_MS }),
    updateAll: (names: string[] = []) =>
      agentRequest<{ task_id: string; added: string[] }>({
        method: "POST",
        path: "/apps-update-queue",
        body: { names },
      }),
    stopUpdateQueue: () =>
      agentRequest<AppUpdateQueue>({ method: "DELETE", path: "/apps-update-queue", timeoutMs: QUICK_MS }),
    gitStatus: (name: string) =>
      agentRequest<GitStatusResp>({
        method: "GET",
        path: `/apps/${encodeURIComponent(name)}/git-status`,
      }),
    sourceState: (name: string) =>
      agentRequest<{ state: "missing" | "empty" | "populated" }>({
        method: "GET",
        path: `/apps/${encodeURIComponent(name)}/source-state`,
        timeoutMs: READ_MS,
      }),
    listEnvFiles: (name: string) =>
      agentRequest<AppEnvFilesResp>({
        method: "GET",
        path: `/apps/${encodeURIComponent(name)}/env-files`,
        timeoutMs: READ_MS,
      }),
    saveEnvFile: (
      name: string,
      body: { path: string; content: string; restart: boolean },
    ) =>
      agentRequest<{ ok: boolean; restarted: string | null }>({
        method: "PUT",
        path: `/apps/${encodeURIComponent(name)}/env-files`,
        body,
      }),
    deleteEnvFile: (
      name: string,
      body: { path: string; restart: boolean },
    ) =>
      agentRequest<{ ok: boolean; restarted: string | null }>({
        method: "DELETE",
        path: `/apps/${encodeURIComponent(name)}/env-files`,
        body,
      }),
    setEntrypoint: (name: string, execStart: string) =>
      agentRequest<{ ok: boolean; restarted: boolean }>({
        method: "PATCH",
        path: `/apps/${encodeURIComponent(name)}/entrypoint`,
        body: { exec_start: execStart },
      }),
    getEnv: (name: string) =>
      agentRequest<{ env: { key: string; value: string }[] }>({
        method: "GET",
        path: `/apps/${encodeURIComponent(name)}/env`,
        timeoutMs: READ_MS,
      }),
    dockerInfo: (name: string) =>
      agentRequest<DockerAppInfo>({
        method: "GET",
        path: `/apps/${encodeURIComponent(name)}/docker`,
        timeoutMs: READ_MS,
      }),
    imageStatus: (name: string) =>
      agentRequest<DockerImageStatus>({
        method: "GET",
        path: `/apps/${encodeURIComponent(name)}/image-status`,
      }),
    setRouting: (
      name: string,
      body: { subdomain: string | null; port: number | null; port_change?: boolean },
    ) =>
      agentRequest<AppRoutingResp>({
        method: "PATCH",
        path: `/apps/${encodeURIComponent(name)}/routing`,
        body,
      }),
  },

  docker: {
    status: () => agentRequest<DockerStatus>({ method: "GET", path: "/docker/status", timeoutMs: READ_MS }),
    imageInfo: (of: { image: string } | { app: string }) =>
      agentRequest<DockerImageInfo>({ method: "GET", path: "/docker/image-info", query: of }),
  },

  services: {
    list: () => agentRequest<ServiceRow[]>({ method: "GET", path: "/services", timeoutMs: READ_MS }),
    action: (unit: string, action: string) =>
      agentRequest<Ok>({
        method: "POST",
        path: `/services/${encodeURIComponent(unit)}/${encodeURIComponent(action)}`,
      }),
  },

  system: {
    services: () =>
      agentRequest<CoreServiceState[]>({ method: "GET", path: "/system/services", timeoutMs: READ_MS }),
    users: () =>
      agentRequest<SystemUserRow[]>({
        method: "GET",
        path: "/system/users",
        timeoutMs: READ_MS,
      }),
    createUser: (body: {
      name: string;
      password: string;
      sudo?: boolean;
      shell?: string;
    }) =>
      agentRequest<{ name: string; uid: number; home: string }>({
        method: "POST",
        path: "/system/users",
        body,
      }),
    deleteUser: (name: string, opts?: { removeHome?: boolean; force?: boolean }) =>
      agentRequest<Ok>({
        method: "DELETE",
        path: `/system/users/${encodeURIComponent(name)}`,
        query: {
          remove_home: opts?.removeHome ? "true" : undefined,
          force: opts?.force ? "true" : undefined,
        },
      }),
    setUserPassword: (name: string, password: string) =>
      agentRequest<Ok>({
        method: "POST",
        path: `/system/users/${encodeURIComponent(name)}/password`,
        body: { password },
      }),
    aptUpgrade: () =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/system/apt-upgrade" }),
    setPanelAccess: (entries: string[]) =>
      agentRequest<Ok>({ method: "PUT", path: "/system/panel-access", body: { entries } }),
    setPanelHost: (
      host: string,
      opts?: { createParentZone?: boolean; issueSsl?: boolean },
    ) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/system/panel-host",
        body: {
          host,
          create_parent_zone: opts?.createParentZone ?? true,
          issue_ssl: opts?.issueSsl ?? true,
        },
      }),
    setRootPassword: (password: string) =>
      agentRequest<{ ok: true }>({
        method: "POST",
        path: "/system/root-password",
        body: { password },
      }),
    updateCheck: () =>
      agentRequest<UpdateCheckResult>({ method: "GET", path: "/system/update-check" }),
    selfUpdate: () =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/system/self-update" }),
    swap: () => agentRequest<SwapStatus>({ method: "GET", path: "/system/swap", timeoutMs: READ_MS }),
    setSwap: (body: { size_mb: number; swappiness: number }) =>
      agentRequest<TaskAccepted>({ method: "PUT", path: "/system/swap", body }),
    hostname: () => agentRequest<HostnameStatus>({ method: "GET", path: "/system/hostname", timeoutMs: READ_MS }),
    setHostname: (hostname: string) =>
      agentRequest<{ hostname: string; steps: string[] }>({
        method: "PUT",
        path: "/system/hostname",
        body: { hostname },
      }),
  },

  ssl: {
    list: () => agentRequest<CertRow[]>({ method: "GET", path: "/ssl", timeoutMs: READ_MS }),
    renew: (domain: string) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/ssl/renew", body: { domain } }),
  },

  dns: {
    listZones: () => agentRequest<ZoneRow[]>({ method: "GET", path: "/dns/zones", timeoutMs: READ_MS }),
    createZone: (name: string, seedIp?: string, opts?: { ipv6?: boolean }) =>
      agentRequest<ZoneRow>({
        method: "POST",
        path: "/dns/zones",
        body: {
          name,
          ...(seedIp ? { seed_ip: seedIp } : {}),
          ...(opts?.ipv6 === undefined ? {} : { ipv6: opts.ipv6 }),
        },
      }),
    deleteZone: (zone: string) =>
      agentRequest<Ok>({ method: "DELETE", path: `/dns/zones/${encodeURIComponent(zone)}` }),
    signZone: (zone: string) =>
      agentRequest<Ok>({ method: "POST", path: `/dns/zones/${encodeURIComponent(zone)}/sign` }),
    reconcileZone: (zone: string) =>
      agentRequest<ReconcileZoneResp>({
        method: "POST",
        path: `/dns/zones/${encodeURIComponent(zone)}/reconcile`,
      }),
    listRecords: (zone: string) =>
      agentRequest<RecordRow[]>({
        method: "GET",
        path: `/dns/zones/${encodeURIComponent(zone)}/records`,
        timeoutMs: READ_MS,
      }),
    createRecord: (zone: string, body: CreateRecord) =>
      agentRequest<RecordRow>({
        method: "POST",
        path: `/dns/zones/${encodeURIComponent(zone)}/records`,
        body,
      }),
    updateRecord: (id: number, body: UpdateRecord) =>
      agentRequest<Ok>({ method: "PATCH", path: `/dns/records/${id}`, body }),
    deleteRecord: (id: number) =>
      agentRequest<Ok>({ method: "DELETE", path: `/dns/records/${id}` }),
    nsPair: (zone?: string) =>
      agentRequest<NsPair>({
        method: "GET",
        path: "/dns/ns-pair",
        query: zone ? { zone } : undefined,
        timeoutMs: READ_MS,
      }),
    publicCheck: (domain: string) =>
      agentRequest<DnsPublicCheck>({
        method: "GET",
        path: `/dns/public-check/${encodeURIComponent(domain)}`,
      }),
    zoneIpv6: (name: string) =>
      agentRequest<DomainIpv6>({
        method: "GET",
        path: `/dns/zones/${encodeURIComponent(name)}/ipv6`,
        timeoutMs: ZONE_IPV6_MS,
      }),
    setZoneIpv6: (name: string, enabled: boolean) =>
      agentRequest<DomainIpv6>({
        method: "PUT",
        path: `/dns/zones/${encodeURIComponent(name)}/ipv6`,
        body: { enabled },
      }),
  },

  ipv6: {
    status: () =>
      agentRequest<Ipv6Status>({ method: "GET", path: "/ipv6/status", timeoutMs: IPV6_STATUS_MS }),
    setSettings: (body: { address?: string; new_domains?: Ipv6NewDomains }) =>
      agentRequest<Ipv6Status>({ method: "PUT", path: "/ipv6/settings", body }),
  },

  mail: {
    listDomains: () => agentRequest<MailDomainRow[]>({ method: "GET", path: "/mail/domains", timeoutMs: READ_MS }),
    createDomain: (name: string, opts?: { issueSsl?: boolean }) =>
      agentRequest<MailDomainCreateResp>({
        method: "POST",
        path: "/mail/domains",
        body: { name, issue_ssl: opts?.issueSsl ?? true },
      }),
    ensureSsl: (name: string) =>
      agentRequest<MailSslResp>({
        method: "POST",
        path: `/mail/domains/${encodeURIComponent(name)}/ssl`,
      }),
    listMailboxes: () => agentRequest<MailboxListResp>({ method: "GET", path: "/mail/mailboxes", timeoutMs: READ_MS }),
    createMailbox: (body: { email: string; password?: string; quota_mb?: number }) =>
      agentRequest<{ email: string; initial_password: string }>({
        method: "POST",
        path: "/mail/mailboxes",
        body,
      }),
    updateMailbox: (email: string, body: { password?: string; quota_mb?: number }) =>
      agentRequest<Ok>({
        method: "PATCH",
        path: `/mail/mailboxes/${encodeURIComponent(email)}`,
        body,
      }),
    mailboxUsage: (email: string) =>
      agentRequest<MailboxUsage>({
        method: "GET",
        path: `/mail/mailboxes/${encodeURIComponent(email)}/usage`,
      }),
    deleteMailbox: (email: string) =>
      agentRequest<{ ok: boolean; maildir_trash_id: string | null; forwarders_removed?: number }>({
        method: "DELETE",
        path: `/mail/mailboxes/${encodeURIComponent(email)}`,
      }),
    listAliases: () => agentRequest<MailAliasRow[]>({ method: "GET", path: "/mail/aliases", timeoutMs: READ_MS }),
    createAlias: (source: string, destinations: string[]) =>
      agentRequest<{ added: number }>({
        method: "POST",
        path: "/mail/aliases",
        body: { source, destinations },
      }),
    deleteAlias: (id: number) =>
      agentRequest<Ok>({ method: "DELETE", path: `/mail/aliases/${id}` }),
    trackDelivery: (address: string, days: number) =>
      agentRequest<MailTrackResp>({
        method: "GET",
        path: "/mail/track",
        query: { address, days },
      }),
    ipSettings: () => agentRequest<MailIpSettings>({ method: "GET", path: "/mail/ip-settings", timeoutMs: READ_MS }),
    setIpSettings: (body: { default_protocol: MailIpProtocol; force?: boolean }) =>
      agentRequest<MailIpSettings>({ method: "PUT", path: "/mail/ip-settings", body }),
    setDomainIpPreference: (
      name: string,
      body: { preference: MailIpPreference; force?: boolean },
    ) =>
      agentRequest<MailIpDomain>({
        method: "PUT",
        path: `/mail/domains/${encodeURIComponent(name)}/ip-preference`,
        body,
      }),
    ipCheck: () => agentRequest<MailIpCheck>({ method: "GET", path: "/mail/ip-check" }),
    domainDnsCheck: (name: string) =>
      agentRequest<MailDomainDnsCheck>({
        method: "GET",
        path: `/mail/domains/${encodeURIComponent(name)}/dns-check`,
      }),
  },

  databases: {
    listUsers: () => agentRequest<DbUser[]>({ method: "GET", path: "/db/users", timeoutMs: READ_MS }),
    listDatabases: () => agentRequest<DbDatabase[]>({ method: "GET", path: "/db/databases", timeoutMs: READ_MS }),
    createUser: (body: { user: string; password?: string; host?: string }) =>
      agentRequest<{ user: string; host: string; initial_password: string }>({
        method: "POST",
        path: "/db/users",
        body,
      }),
    setUserPassword: (user: string, body: { host?: string; password?: string }) =>
      agentRequest<{ user: string; host: string; password: string }>({
        method: "POST",
        path: `/db/users/${encodeURIComponent(user)}/password`,
        body,
      }),
    createDatabase: (name: string) =>
      agentRequest<DbDatabase>({ method: "POST", path: "/db/databases", body: { name } }),
    grant: (body: { user: string; host?: string; database: string; privileges?: string }) =>
      agentRequest<Ok>({ method: "POST", path: "/db/grant", body }),
    revoke: (body: { user: string; host?: string; database: string }) =>
      agentRequest<Ok>({ method: "POST", path: "/db/revoke", body }),
    importSql: (body: {
      root: string;
      path: string;
      target_db?: string;
      create_target?: boolean;
      drop_first?: boolean;
    }) =>
      agentRequest<DbImportAccepted>({ method: "POST", path: "/db/import", body }),
    deleteUser: (user: string, host?: string) =>
      agentRequest<Ok>({
        method: "DELETE",
        path: `/db/users/${encodeURIComponent(user)}`,
        query: { host },
      }),
    deleteDatabase: (name: string) =>
      agentRequest<Ok>({ method: "DELETE", path: `/db/databases/${encodeURIComponent(name)}` }),
  },

  postgres: {
    listUsers: () =>
      agentRequest<PgRole[]>({ method: "GET", path: "/pg/users", timeoutMs: READ_MS }),
    listDatabases: () =>
      agentRequest<PgDatabase[]>({ method: "GET", path: "/pg/databases", timeoutMs: READ_MS }),
    createRole: (body: { user: string; password?: string; superuser?: boolean }) =>
      agentRequest<{ user: string; initial_password: string }>({
        method: "POST",
        path: "/pg/users",
        body,
      }),
    setRolePassword: (user: string, body: { password?: string }) =>
      agentRequest<{ user: string; password: string }>({
        method: "POST",
        path: `/pg/users/${encodeURIComponent(user)}/password`,
        body,
      }),
    createDatabase: (body: { name: string; owner?: string }) =>
      agentRequest<PgDatabase>({
        method: "POST",
        path: "/pg/databases",
        body,
      }),
    updateDatabase: (
      name: string,
      body: { new_name?: string; owner?: string },
    ) =>
      agentRequest<Ok>({
        method: "PATCH",
        path: `/pg/databases/${encodeURIComponent(name)}`,
        body,
      }),
    grant: (body: { user: string; database: string; privileges?: string }) =>
      agentRequest<Ok>({ method: "POST", path: "/pg/grant", body }),
    deleteRole: (user: string) =>
      agentRequest<Ok>({
        method: "DELETE",
        path: `/pg/users/${encodeURIComponent(user)}`,
      }),
    deleteDatabase: (name: string) =>
      agentRequest<Ok>({
        method: "DELETE",
        path: `/pg/databases/${encodeURIComponent(name)}`,
      }),
    pgvectorStatus: () =>
      agentRequest<{ available: boolean; enabled: string[] }>({
        method: "GET",
        path: "/pg/pgvector",
        timeoutMs: READ_MS,
      }),
    enablePgvector: (database: string) =>
      agentRequest<Ok>({
        method: "POST",
        path: "/pg/pgvector/enable",
        body: { database },
      }),
    disablePgvector: (database: string) =>
      agentRequest<Ok>({
        method: "POST",
        path: "/pg/pgvector/disable",
        body: { database },
      }),
  },

  notifications: {
    check: (channel: string, target: string, secret: string | null) =>
      agentRequest<Ok>({ method: "POST", path: "/notifications/check", body: { channel, target, secret } }),
    test: (channel: string, target: string, secret: string | null) =>
      agentRequest<Ok>({ method: "POST", path: "/notifications/test", body: { channel, target, secret } }),
    send: (event: string, subject: string, body: string) =>
      agentRequest<Ok>({ method: "POST", path: "/notifications/send", body: { event, subject, body } }),
  },

  backups: {
    list: () => agentRequest<Snapshot[]>({ method: "GET", path: "/backups" }),
    run: (paths?: string[]) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/backups/run", body: { paths } }),
    restore: (snapshot: string, target: string) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/backups/restore",
        body: { snapshot, target },
      }),
    status: () => agentRequest<BackupStatus>({ method: "GET", path: "/backups/status", timeoutMs: READ_MS }),
    saveSchedule: (change: BackupScheduleChange) =>
      agentRequest<BackupStatus>({ method: "PUT", path: "/backups/schedule", body: change }),
    testOffsite: (place: BackupPlace) =>
      agentRequest<Ok>({
        method: "POST",
        path: "/backups/offsite/test",
        body: { ...place, enabled: true },
        timeoutMs: STORAGE_MS,
      }),
    saveOffsite: (place: BackupPlace) =>
      agentRequest<Ok>({
        method: "PUT",
        path: "/backups/offsite",
        body: { ...place, enabled: true },
        timeoutMs: STORAGE_MS,
      }),
    turnOffOffsite: () => agentRequest<Ok>({ method: "PUT", path: "/backups/offsite", body: { enabled: false } }),
    password: () => agentRequest<BackupPassword>({ method: "POST", path: "/backups/password" }),
  },

  serverSnapshots: {
    list: () =>
      agentRequest<ServerSnapshotList>({ method: "GET", path: "/server-snapshots", timeoutMs: READ_MS }),
    estimate: (drive: boolean) =>
      agentRequest<ServerSnapshotEstimate>({
        method: "GET",
        path: "/server-snapshots/estimate",
        query: { drive },
      }),
    create: (passphrase: string, includeDrive: boolean, pauseDocker: boolean) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/server-snapshots",
        body: { passphrase, include_drive: includeDrive, pause_docker: pauseDocker },
      }),
    delete: (name: string) =>
      agentRequest<Ok>({ method: "DELETE", path: `/server-snapshots/${encodeURIComponent(name)}` }),
    pull: (url: string, secret: string) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/server-snapshots/pull", body: { url, secret } }),
    importPreflight: (name: string, passphrase: string) =>
      agentRequest<ImportPreflight>({
        method: "POST",
        path: "/server-snapshots/import/preflight",
        body: { name, passphrase },
        timeoutMs: READ_MS,
      }),
    import: (name: string, passphrase: string, replacesOld: boolean) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/server-snapshots/import",
        body: { name, passphrase, replaces_old: replacesOld },
        timeoutMs: READ_MS,
      }),
    discardImport: (name: string) =>
      agentRequest<Ok>({ method: "POST", path: "/server-snapshots/import/discard", body: { name }, timeoutMs: READ_MS }),
  },

  firewall: {
    status: () => agentRequest<FirewallStatus>({ method: "GET", path: "/firewall/status" }),
    allow: (port: number, proto = "tcp", force = false) =>
      agentRequest<Ok>({
        method: "POST",
        path: "/firewall/allow",
        body: { port, proto, ...(force ? { force: true } : {}) },
      }),
    deny: (port: number, proto = "tcp", force = false) =>
      agentRequest<Ok>({
        method: "POST",
        path: "/firewall/deny",
        body: { port, proto, ...(force ? { force: true } : {}) },
      }),
    enable: (sshFrom: "ask" | "anywhere" | "rules") =>
      agentRequest<Ok>({ method: "POST", path: "/firewall/enable", query: { ssh_from: sshFrom } }),
    setFail2banPolicy: (body: {
      bantime: string;
      findtime: string;
      maxretry: number;
      jails: string[];
    }) => agentRequest<Ok>({ method: "POST", path: "/fail2ban/policy", body }),
    jails: () => agentRequest<JailRow[]>({ method: "GET", path: "/fail2ban/jails" }),
    unban: (jail: string, ip: string) =>
      agentRequest<Ok>({ method: "POST", path: "/fail2ban/unban", body: { jail, ip } }),
    unbanAll: (jail: string) =>
      agentRequest<Ok>({ method: "POST", path: "/fail2ban/unban-all", body: { jail } }),
    failedByIp: (jail: string) =>
      agentRequest<FailedByIp[]>({
        method: "GET",
        path: `/fail2ban/jails/${encodeURIComponent(jail)}/failed-by-ip`,
      }),
    syncOperatorIgnoreip: () =>
      agentRequest<Ok>({ method: "POST", path: "/firewall/sync-operator-ignoreip" }),
  },

  ssh: {
    list: (user: string) =>
      agentRequest<KeyRow[]>({
        method: "GET",
        path: "/ssh/keys",
        query: { user },
        timeoutMs: READ_MS,
      }),
    add: (body: { user: string; key: string; label?: string }) =>
      agentRequest<Ok>({ method: "POST", path: "/ssh/keys", body }),
    remove: (fp: string, user: string, purgeKeypair?: string, force?: boolean) =>
      agentRequest<Ok>({
        method: "DELETE",
        path: `/ssh/keys/${encodeURIComponent(fp)}`,
        query: { user, purge_keypair: purgeKeypair, force: force ? "true" : undefined },
      }),
    getConfig: () => agentRequest<SshServerConfig>({ method: "GET", path: "/ssh/config" }),
    setConfig: (body: {
      port?: number;
      idle_timeout_minutes?: number;
      password_auth?: boolean;
      permit_root_login?: SshRootLogin;
      force?: boolean;
    }) => agentRequest<Ok>({ method: "PATCH", path: "/ssh/config", body }),
    getPublicKey: (fp: string, user: string) =>
      agentRequest<{ content: string }>({
        method: "GET",
        path: `/ssh/keys/${encodeURIComponent(fp)}/public`,
        query: { user },
      }),
    getPrivateKey: (user: string, name: string) =>
      agentRequest<{ content: string }>({
        method: "GET",
        path: "/ssh/keypair/private",
        query: { user, name },
      }),
    updatePublicKey: (fp: string, user: string, content: string, force?: boolean) =>
      agentRequest<{ ok: true; fingerprint: string | null }>({
        method: "PUT",
        path: `/ssh/keys/${encodeURIComponent(fp)}/public`,
        query: { user },
        body: { content, force },
      }),
    updatePrivateKey: (user: string, name: string, content: string) =>
      agentRequest<{ ok: true; fingerprint: string | null }>({
        method: "PUT",
        path: "/ssh/keypair/private",
        query: { user, name },
        body: { content },
      }),
    getAuthorizedKeysFile: (user: string) =>
      agentRequest<{ content: string; seen?: string }>({
        method: "GET",
        path: "/ssh/files/authorized_keys",
        query: { user },
      }),
    putAuthorizedKeysFile: (user: string, content: string, seen?: string, force?: boolean) =>
      agentRequest<{ ok: true }>({
        method: "PUT",
        path: "/ssh/files/authorized_keys",
        query: { user },
        body: { content, seen, force },
      }),
    getConfigFile: (user: string) =>
      agentRequest<{ content: string; seen?: string }>({
        method: "GET",
        path: "/ssh/files/config",
        query: { user },
      }),
    putConfigFile: (user: string, content: string, seen?: string) =>
      agentRequest<{ ok: true }>({
        method: "PUT",
        path: "/ssh/files/config",
        query: { user },
        body: { content, seen },
      }),
    generateKeypair: (body: { user: string; name: string }) =>
      agentRequest<{
        ok: true;
        public_key: string;
        private_key_path: string;
        public_key_path: string;
      }>({
        method: "POST",
        path: "/ssh/keypair",
        body,
      }),
  },

  cron: {
    list: () => agentRequest<CronJobRow[]>({ method: "GET", path: "/cron/jobs", timeoutMs: READ_MS }),
    create: (body: { schedule: string; user: string; command: string; label?: string }) =>
      agentRequest<CronJobRow>({ method: "POST", path: "/cron/jobs", body }),
    delete: (id: string) =>
      agentRequest<Ok>({ method: "DELETE", path: `/cron/jobs/${encodeURIComponent(id)}` }),
  },

  files: {
    roots: () => agentRequest<FileRoot[]>({ method: "GET", path: "/files/roots", timeoutMs: READ_MS }),
    list: (root: string, path = "") =>
      agentRequest<FileListing>({
        method: "GET",
        path: "/files/list",
        timeoutMs: READ_MS,
        query: { root, path },
      }),
    mkdir: (root: string, path: string, name: string) =>
      agentRequest<{ ok: boolean; path: string }>({
        method: "POST",
        path: "/files/mkdir",
        body: { root, path, name },
      }),
    newFile: (root: string, path: string, name: string) =>
      agentRequest<{ ok: boolean; path: string }>({
        method: "POST",
        path: "/files/new-file",
        body: { root, path, name },
      }),
    rename: (root: string, path: string, newName: string) =>
      agentRequest<{ ok: boolean; path: string }>({
        method: "POST",
        path: "/files/rename",
        body: { root, path, new_name: newName },
      }),
    move: (root: string, paths: string[], dest: string) =>
      agentRequest<FileBatchResult>({
        method: "POST",
        path: "/files/move",
        body: { root, paths, dest },
      }),
    trash: (root: string, paths: string[]) =>
      agentRequest<FileBatchResult>({
        method: "POST",
        path: "/files/trash",
        body: { root, paths },
      }),
    listTrash: () => agentRequest<TrashRow[]>({ method: "GET", path: "/files/trash" }),
    restore: (id: string) =>
      agentRequest<{ ok: boolean; restored_to: string }>({
        method: "POST",
        path: "/files/trash/restore",
        body: { id },
      }),
    purge: (id: string) =>
      agentRequest<Ok>({
        method: "DELETE",
        path: `/files/trash/${encodeURIComponent(id)}`,
      }),
    emptyTrash: () => agentRequest<Ok>({ method: "POST", path: "/files/trash/empty" }),
  },

  sites: {
    list: () => agentRequest<SiteListEntry[]>({ method: "GET", path: "/sites", timeoutMs: READ_MS }),
    create: (body: CreateSite) =>
      agentRequest<CreateSiteResponse>({ method: "POST", path: "/sites", body }),
    update: (domain: string, body: UpdateSite) =>
      agentRequest<CreateSiteResponse>({
        method: "PATCH",
        path: `/sites/${encodeURIComponent(domain)}`,
        body,
      }),
    delete: (domain: string) =>
      agentRequest<Ok & { warning?: string }>({
        method: "DELETE",
        path: `/sites/${encodeURIComponent(domain)}`,
      }),
    status: (domain: string) =>
      agentRequest<SiteStatus>({
        method: "GET",
        path: `/sites/${encodeURIComponent(domain)}/status`,
        timeoutMs: READ_MS,
      }),
  },
  nginxCustom: {
    get: (domain: string) =>
      agentRequest<NginxCustomDirectives>({
        method: "GET",
        path: `/sites/${encodeURIComponent(domain)}/nginx-custom`,
        timeoutMs: READ_MS,
      }),
    put: (domain: string, directives: string) =>
      agentRequest<NginxCustomDirectives>({
        method: "PUT",
        path: `/sites/${encodeURIComponent(domain)}/nginx-custom`,
        body: { directives },
      }),
  },
  redirects: {
    put: (domain: string, rules: RedirectRuleInput[]) =>
      agentRequest<Ok>({
        method: "PUT",
        path: `/redirects/${encodeURIComponent(domain)}`,
        body: { rules },
      }),
  },

  tasks: {
    list: () => agentRequest<TaskState[]>({ method: "GET", path: "/tasks", timeoutMs: QUICK_MS }),
    get: (id: string) =>
      agentRequest<TaskState>({ method: "GET", path: `/tasks/${encodeURIComponent(id)}`, timeoutMs: QUICK_MS }),
  },

  quickInstall: {
    list: (opts?: { checkUpdates?: boolean }) =>
      agentRequest<QuickInstallRecipe[]>({
        method: "GET",
        path: "/quick-install",
        timeoutMs: READ_MS,
        query: opts?.checkUpdates ? { check_updates: true } : undefined,
      }),
    run: (slug: string) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: `/quick-install/${encodeURIComponent(slug)}`,
      }),
    setBind: (slug: string, bind: string) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: `/quick-install/${encodeURIComponent(slug)}/bind`,
        body: { bind },
      }),
    getRoundcubeSettings: () =>
      agentRequest<RoundcubeSettings>({
        method: "GET",
        path: "/quick-install/roundcube/settings",
        timeoutMs: READ_MS,
      }),
    updateRoundcubeSettings: (req: {
      mail_host: string;
      imap_port: number;
      smtp_port: number;
    }) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/quick-install/roundcube/settings",
        body: req,
      }),
    getN8nSettings: () =>
      agentRequest<N8nSettings>({
        method: "GET",
        path: "/quick-install/n8n/settings",
        timeoutMs: READ_MS,
      }),
    updateN8nSettings: (req: {
      host: string;
      protocol: "http" | "https";
      webhook_url: string;
    }) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/quick-install/n8n/settings",
        body: req,
      }),
    updateN8n: () =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/quick-install/n8n/update",
      }),
    getPhpMyAdminSettings: () =>
      agentRequest<PhpMyAdminSettings>({
        method: "GET",
        path: "/quick-install/phpmyadmin/settings",
        timeoutMs: READ_MS,
      }),
    updatePhpMyAdminSettings: (req: { absolute_uri: string }) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/quick-install/phpmyadmin/settings",
        body: req,
      }),
  },

  transfers: {
    inventory: () =>
      agentRequest<TransferInventory>({ method: "GET", path: "/transfers/inventory", timeoutMs: READ_MS }),
    plan: (selection: TransferSelection) =>
      agentRequest<TransferManifest>({ method: "POST", path: "/transfers/plan", body: selection, timeoutMs: READ_MS }),
    export: (id: string, passphrase: string, selection: TransferSelection) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/transfers/export",
        body: { id, passphrase, selection },
        timeoutMs: READ_MS,
      }),
    bundle: (name: string) =>
      agentRequest<TransferBundleInfo>({
        method: "GET",
        path: `/transfers/bundles/${encodeURIComponent(name)}`,
        timeoutMs: QUICK_MS,
      }),
    deleteBundle: (name: string) =>
      agentRequest<Ok>({ method: "DELETE", path: `/transfers/bundles/${encodeURIComponent(name)}`, timeoutMs: QUICK_MS }),
    check: (manifest: TransferManifest) =>
      agentRequest<TransferCheck>({ method: "POST", path: "/transfers/check", body: manifest, timeoutMs: READ_MS }),
    pull: (id: string, url: string, secret: string) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/transfers/pull", body: { id, url, secret }, timeoutMs: READ_MS }),
    manifest: (id: string, passphrase: string) =>
      agentRequest<TransferManifest>({
        method: "POST",
        path: "/transfers/manifest",
        body: { id, passphrase },
        timeoutMs: READ_MS,
      }),
    import: (id: string, passphrase: string) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/transfers/import", body: { id, passphrase }, timeoutMs: READ_MS }),
    discard: (id: string) =>
      agentRequest<Ok>({ method: "POST", path: "/transfers/discard", body: { id }, timeoutMs: READ_MS }),
    status: (id: string) =>
      agentRequest<TransferStatus>({ method: "GET", path: `/transfers/${encodeURIComponent(id)}/status`, timeoutMs: QUICK_MS }),
    mailsyncExport: (id: string, passphrase: string, domains: string[], since: number) =>
      agentRequest<TaskAccepted>({
        method: "POST",
        path: "/transfers/mailsync/export",
        body: { id, passphrase, domains, since },
        timeoutMs: READ_MS,
      }),
    mailsyncImport: (id: string, passphrase: string) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/transfers/mailsync/import", body: { id, passphrase }, timeoutMs: READ_MS }),
    remove: (manifest: TransferManifest) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/transfers/remove", body: manifest, timeoutMs: READ_MS }),
  },

  serverReset: {
    start: (plan: ResetPlan) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/server-reset", body: plan, timeoutMs: QUICK_MS }),
  },

  tailscale: {
    status: () => agentRequest<TailscaleStatus>({ method: "GET", path: "/tailscale/status", timeoutMs: READ_MS }),
    login: (body: TailscaleOptions & { auth_key: string }) =>
      agentRequest<TaskAccepted>({ method: "POST", path: "/tailscale/login", body }),
    saveSettings: (body: TailscaleOptions) =>
      agentRequest<TailscaleSteps>({ method: "PUT", path: "/tailscale/settings", body }),
    connect: () => agentRequest<TailscaleSteps>({ method: "POST", path: "/tailscale/connect" }),
    disconnect: () =>
      agentRequest<TailscaleSteps>({ method: "POST", path: "/tailscale/disconnect" }),
    logout: () => agentRequest<TailscaleSteps>({ method: "POST", path: "/tailscale/logout" }),
  },

  privacy: {
    status: () => agentRequest<PrivacyStatus>({ method: "GET", path: "/privacy/status", timeoutMs: READ_MS }),
    apply: () => agentRequest<PrivacyStatus>({ method: "POST", path: "/privacy/apply", body: {} }),
    subjectSearch: (body: SubjectQuery) =>
      agentRequest<SubjectReport>({
        method: "POST",
        path: "/privacy/subject/search",
        body,
        timeoutMs: SUBJECT_SEARCH_MS,
      }),
    subjectErase: (body: SubjectQuery & { sources: string[] }) =>
      agentRequest<SubjectEraseResult>({ method: "POST", path: "/privacy/subject/erase", body }),
  },
};

export type PrivacyPart = {
  id: string;
  label: string;
  wanted: string;
  actual: string;
  ok: boolean;
  detail: string;
};
export type PrivacyStatus = {
  log_ip: "full" | "masked";
  log_query: "keep" | "strip";
  retention_days: number | null;
  parts: PrivacyPart[];
  notes: string[];
};

export type SubjectKind = "email" | "ip";
export type SubjectQuery = { kind: SubjectKind; value: string };
export type SubjectSource = {
  id: string;
  label: string;
  count: number;
  samples: string[];
  truncated: boolean;
  erasable: boolean;
  note: string;
};
export type SubjectReport = { kind: SubjectKind; value: string; sources: SubjectSource[] };
export type SubjectEraseItem = { id: string; ok: boolean; changed: number; detail: string };
export type SubjectEraseResult = { results: SubjectEraseItem[] };

export type TailscaleOptions = {
  hostname: string;
  ssh: boolean;
  accept_routes: boolean;
  accept_dns: boolean;
  exit_node: boolean;
};

export type TailscaleNode = {
  name: string;
  dns_name: string;
  ips: string[];
  os: string;
  online: boolean;
  last_seen: string | null;
  exit_node: boolean;
  exit_node_option: boolean;
};

export type TailscaleStatus = {
  installed: boolean;
  version: string | null;
  daemon: string;
  server_hostname: string;
  backend_state: string | null;
  auth_url: string | null;
  login_task: string | null;
  node: TailscaleNode | null;
  tailnet: string | null;
  user: string | null;
  peers: TailscaleNode[];
  health: string[];
  prefs: (TailscaleOptions & { advertised_routes: string[]; shields_up: boolean }) | null;
  error: string | null;
};

export type TailscaleSteps = { steps: string[] };

export type RoundcubeSettings = {
  mail_host: string;
  imap_port: number;
  smtp_port: number;
  detected_mail_host: string | null;
  in_sync: boolean;
};

export type N8nSettings = {
  host: string;
  protocol: string;
  webhook_url: string;
  bind: string;
  suggested_domains: string[];
};

export type PhpMyAdminSettings = {
  absolute_uri: string;
  bind: string;
  suggested_domains: string[];
};

export type FileRoot = {
  id: string;
  label: string;
  path: string;
  description: string;
  writable: boolean;
  exists: boolean;
};

export type FileEntry = {
  name: string;
  kind: "dir" | "file" | "symlink" | "other";
  size: number;
  modified: string | null;
  mode: string;
  owner: string;
  group: string;
  link_target: string | null;
  link_is_dir: boolean;
  locked: boolean;
};

export type FileListing = {
  root: FileRoot;
  path: string;
  abs_path: string;
  writable: boolean;
  entries: FileEntry[];
  truncated: boolean;
};

export type FileBatchResult = {
  ok: boolean;
  moved?: number;
  trashed?: number;
  errors: string[];
};

export type TrashRow = {
  id: string;
  name: string;
  kind: string;
  root_id: string;
  original_path: string;
  size: number;
  trashed_at: string;
  days_left: number;
};

export type SshRootLogin = "yes" | "prohibit-password" | "forced-commands-only" | "no";

export type SshServerConfig = {
  port: number;
  idle_timeout_minutes: number;
  password_auth: boolean;
  permit_root_login: SshRootLogin;
};

export type SystemUserRow = {
  name: string;
  uid: number;
  home: string;
  shell: string;
  is_human: boolean;
  sudo: boolean;
  reserved: boolean;
};

export type QuickInstallRecipe = {
  slug: string;
  name: string;
  description: string;
  default_port: number;
  installed: boolean;
  web_ui: boolean;
  bind: string | null;
  update_available: boolean | null;
};

export type Ok = { ok: boolean };
export type TaskAccepted = { task_id: string };

export type ServerSnapshotSection = {
  id: string;
  bytes: number;
  files: number;
  skipped: number;
  changed: number;
};

export type ServerSnapshot = {
  name: string;
  kind: string;
  format: number;
  size: number;
  sha256: string;
  created_at: string;
  panel_commit: string;
  panel_dirty: boolean;
  source_host: string;
  include_drive: boolean;
  sections: ServerSnapshotSection[];
  origin: string;
  location: "local" | "incoming";
  import_unfinished: boolean;
};

export type ServerSnapshotList = {
  snapshots: ServerSnapshot[];
  free_bytes: number | null;
};

export type ImportCheck = { id: string; level: "ok" | "warn" | "block"; message: string };

export type ImportPreflight = {
  manifest: {
    created_at: string;
    format: number;
    panel: { commit: string; dirty: boolean };
    source: { hostname: string; panel_host: string; ipv4: string | null; ipv6: string | null };
    platform: { os: string; os_version: string; arch: string };
    options: { include_drive: boolean };
    inventory: {
      apps: string[];
      sites: string[];
      certs: string[];
      dns_zones: string[];
      mail_domains: string[];
      mailboxes: number;
      mariadb_databases: string[];
      mariadb_users: number;
      postgres_databases: string[];
      cron_jobs: number;
      system_users: string[];
      panel_users: number;
      docker_volumes: string[];
      containers: string[];
      tailscale: boolean;
    };
    sections: { id: string; title: string; est_bytes: number }[];
  };
  checks: ImportCheck[];
  can_import: boolean;
  resumable: boolean;
  done_steps: string[];
};

export type ServerSnapshotEstimate = {
  include_drive: boolean;
  sections: { id: string; title: string; bytes: number; files: number }[];
  database_bytes: number;
  total_bytes: number;
  need_bytes: number;
  free_bytes: number | null;
  fits: boolean;
  drive_bytes: number;
};

export type SysInfo = {
  uptime_secs: number;
  load_1: number;
  load_5: number;
  load_15: number;
  mem_total_kb: number;
  mem_available_kb: number;
  swap_total_kb: number;
  swap_free_kb: number;
  cpu_count: number;
  disk: { mount: string; total_bytes: number; free_bytes: number }[];
  net: { iface: string; rx_bytes: number; tx_bytes: number }[];
};

export type FolderKind = "data" | "system" | "cache" | "leftover";

export type FolderSize = {
  path: string;
  label: string;
  kind: FolderKind;
  parent: string | null;
  bytes: number | null;
};

export type FolderSizes = {
  mount: string;
  total_bytes: number;
  used_bytes: number;
  avail_bytes: number;
  measured_at: string;
  took_ms: number;
  folders: FolderSize[];
};

export type SwapArea = {
  name: string;
  kind: string;
  size_bytes: number;
  used_bytes: number;
};

export type SwapStatus = {
  path: string;
  unsupported: string | null;
  file_bytes: number | null;
  active: boolean;
  size_bytes: number;
  used_bytes: number;
  in_fstab: boolean;
  other: SwapArea[];
  leftover_bridge: string | null;
  swappiness: number;
  mem_total_bytes: number;
  mem_available_bytes: number;
  disk_total_bytes: number;
  disk_free_bytes: number;
  disk_reserve_bytes: number;
  min_mb: number;
  max_mb: number;
  busy: boolean;
};

export type HostnameStatus = {
  hostname: string;
  running: string;
  cloud_init: boolean;
  preserved: boolean;
};

export type AppRow = {
  name: string;
  subdomain: string;
  port: number;
  source_dir: string;
  active: string;
  sub: string;
  kind: "panel" | "external";
  source_dir_state: "missing" | "empty" | "populated" | "none";
  runtime: "node" | "docker";
  image: string | null;
  docker_build: boolean;
};

export type DockerBuildSpec = {
  context: string;
  dockerfile: string;
  args: { key: string; value: string }[];
};

export type DockerSpec = {
  image: string;
  container_port: number;
  volumes: string[];
  memory_mb: number;
  cpus: number;
  build?: DockerBuildSpec | null;
};

export type DockerAppInfo = {
  spec: DockerSpec;
  current_id: string | null;
  previous_id: string | null;
  current_commit: string | null;
  previous_commit: string | null;
  volumes: { container_path: string; volume: string; host_path: string | null }[];
};

export type DockerImageStatus = {
  image: string;
  current_id: string | null;
  update_available: boolean | null;
  error: string | null;
};

export type DockerImageInfo = {
  id: string;
  exposed_ports: number[];
  volumes: string[];
  user: string;
};

export type DockerStatus = {
  installed: boolean;
  running: boolean;
  version: string | null;
};

export type AppUpdateOutcome = {
  name: string;
  result: "updated" | "up_to_date" | "failed" | "skipped";
  detail: string;
  task_id: string | null;
};

export type AppUpdateQueue = {
  running: boolean;
  task_id: string | null;
  current: { name: string; step: "checking" | "updating"; task_id: string | null } | null;
  waiting: string[];
  done: AppUpdateOutcome[];
};

export type GitStatusResp = {
  has_repo: boolean;
  behind: number;
  ahead: number;
  current_sha: string | null;
  upstream_sha: string | null;
  error: string | null;
};

export type AppEnvFile = {
  path: string;
  abs_path: string;
  size: number;
  content: string;
  too_large: boolean;
};

export type AppEnvFilesResp = {
  source_dir: string;
  files: AppEnvFile[];
  truncated: boolean;
};

export type CreateApp = {
  name: string;
  source_dir: string;
  port: number;
  subdomain: string;
  runtime: string;
  exec_start?: string;
  env?: { key: string; value: string }[];
  issue_ssl: boolean;
  skip_dns_check?: boolean;
  repo_url?: string;
  step?: "pull" | "install" | "build" | "deploy" | "all";
  docker?: DockerSpec;
};

export type AppRoutingResp = {
  ok: boolean;
  state: "assigned" | "unassigned" | "stopped" | "kept";
  bound: boolean;
  log: string[];
};

export type ServiceRow = {
  unit: string;
  load: string;
  active: string;
  sub: string;
  description: string;
};

export type CoreServiceState = {
  name: string;
  package: string;
  unit: string;
  installed: boolean;
  active: boolean;
  enabled: boolean;
  quick_install_slug: string | null;
};

export type UpdateCheckResult = {
  up_to_date: boolean;
  behind: number;
  ahead: number;
  current_commit: string;
  target_commit: string;
  repo_dir: string;
  fetch_error: string | null;
};

export type CertRow = {
  domain: string;
  not_after: string;
  days_remaining: number;
  serving: boolean;
};

export type ZoneRow = {
  id: number;
  name: string;
  type: string;
  records: number;
  ipv6?: boolean;
};
export type RecordRow = {
  id: number;
  name: string;
  type: string;
  content: string;
  ttl: number;
  prio: number;
  disabled: boolean;
};
export type CreateRecord = {
  name: string;
  type: string;
  content: string;
  ttl?: number;
  prio?: number;
};
export type UpdateRecord = {
  content?: string;
  ttl?: number;
  disabled?: boolean;
  prio?: number;
  name?: string;
  type?: string;
};
export type NsGlueHost = {
  host: string;
  ipv4: string | null;
  ipv6: string | null;
};
export type NsPair = {
  mode: "shared" | "per_zone";
  ns1: string | null;
  ns2: string | null;
  server_ipv4: string | null;
  server_ipv6: string | null;
  zone: {
    name: string;
    hosted_here: boolean;
    served_ns: string[];
    ipv6: boolean;
    glue: NsGlueHost[];
  } | null;
  notes: string[];
};
export type DnsPublicCheck = {
  domain: string;
  expected_ns: string[];
  hosted_here: boolean;
  registry: { ns: string[] } | { error: string };
  public: { ns: string[]; soa_mname: string | null; serial: number | null; error?: string };
  nameservers: { host: string; addresses: string[]; answers: boolean; serial: number | null; note?: string }[];
  delegated_here: boolean;
  serial_matches: boolean;
  status: "ok" | "pending" | "elsewhere" | "failed";
  notes: string[];
};
export type ReconcileZoneResp = {
  added: string[];
  updated: string[];
  unchanged: string[];
  non_standard_extras: string[];
  removed?: string[];
};

export type MailDomainRow = {
  id: number;
  name: string;
  mailboxes: number;
  ip_preference?: MailIpPreference;
};

export type MailIpProtocol = "ipv4" | "ipv6";
export type MailIpPreference = "default" | "ipv4" | "ipv6";
export type MailIpDomain = {
  name: string;
  preference: MailIpPreference;
  effective: MailIpProtocol;
};
export type MailIpSettings = {
  default_protocol: MailIpProtocol;
  server_ipv4: string | null;
  server_ipv6: string | null;
  domains: MailIpDomain[];
  notes: string[];
  ipv6_active?: boolean;
};
export type MailCheckStatus = "ok" | "warn" | "fail";
export type MailCheckItem = {
  id: string;
  label: string;
  status: MailCheckStatus;
  detail: string;
};
export type MailIpFamilyCheck = {
  address: string | null;
  ready: boolean;
  checks: MailCheckItem[];
};
export type MailIpCheck = {
  helo_host: string;
  ipv4: MailIpFamilyCheck;
  ipv6: MailIpFamilyCheck;
};
export type MailDomainDnsCheck = {
  domain: string;
  managed: boolean;
  checks: MailCheckItem[];
};
export type Ipv6NewDomains = "on" | "off";
export type Ipv6Candidate = {
  address: string;
  device: string;
  note: string;
};
export type Ipv6Source = "setting" | "hostname" | "interface" | "none";
export type Ipv6Status = {
  address: string | null;
  source: Ipv6Source;
  setting: string;
  candidates: Ipv6Candidate[];
  new_domains: Ipv6NewDomains;
  domains_on: number;
  domains_total: number;
  notes: string[];
};
export type DomainIpv6Record = {
  name: string;
  type: "AAAA" | "TXT";
  content: string;
  present: boolean;
};
export type DomainIpv6 = {
  domain: string;
  enabled: boolean;
  address: string | null;
  can_enable: boolean;
  records: DomainIpv6Record[];
  checks: MailCheckItem[];
  notes: string[];
};
export type MailDomainCreateResp = {
  name: string;
  dkim_status: string;
  records_published: boolean;
  note: string;
  ssl_task_id: string | null;
};

export type MailSslResp = {
  task_id: string | null;
  already_covered: boolean;
};
export type MailboxRow = { id: number; email: string; quota_mb: number };
export type MailboxListResp = { server: string; mailboxes: MailboxRow[] };
export type MailboxUsage = { usage_bytes: number; usage_mb: number };
export type MailAliasRow = { id: number; source: string; destination: string };
export type MailTrackStatus =
  | "delivered"
  | "sent"
  | "deferred"
  | "bounced"
  | "expired"
  | "rejected"
  | "queued";
export type MailTrackRow = {
  time: string;
  queue_id: string | null;
  from: string;
  to: string;
  orig_to: string | null;
  status: MailTrackStatus;
  detail: string;
};
export type MailTrackResp = {
  address: string;
  days: number;
  rows: MailTrackRow[];
  truncated: boolean;
};

export type DbUser = { user: string; host: string };
export type DbGrantedUser = { user: string; host: string };
export type DbDatabase = { name: string; users: DbGrantedUser[] };

export type DbImportAccepted = {
  task_id: string;
  database: string;
  dump_defines_db: boolean;
};

export type PgRole = { user: string; superuser: boolean };
export type PgDatabase = { name: string; owner: string };

export type Snapshot = { id: string; time: string; paths: string[]; hostname: string; incomplete: boolean };

export type BackupEvery = "6h" | "12h" | "day" | "week";

export type BackupScheduleChange = {
  enabled?: boolean;
  every?: BackupEvery;
  time?: string;
  weekday?: number;
  keep?: number;
};

export type BackupPlace = {
  address: string;
  bucket: string;
  folder: string;
  region: string;
  access_key: string;
  secret_key: string;
};

export type BackupPassword = { password: string; repository: string | null; region: string };

export type BackupStatus = {
  enabled: boolean;
  every: BackupEvery;
  time: string;
  weekday: number;
  keep: number;
  time_zone: string;
  next_at: string | null;
  last: {
    task_id: string;
    automatic: boolean;
    started_at: string;
    finished_at: string | null;
    outcome: "ok" | "partial" | "failed" | null;
    message: string | null;
    total_bytes: number | null;
    added_bytes: number | null;
  } | null;
  last_complete_at: string | null;
  repository_bytes: number | null;
  offsite: {
    available: boolean;
    enabled: boolean;
    address: string;
    bucket: string;
    folder: string;
    region: string;
    copying: boolean;
    waiting: boolean;
    copied_at: string | null;
    backup_at: string | null;
    error: string | null;
    error_at: string | null;
    retry_at: string | null;
  };
};

export type ListeningPort = {
  proto: "tcp" | "udp";
  address: string;
  port: number;
  process: string;
};

export type FirewallStatus = {
  ufw_enabled: boolean;
  rules: string[];
  listening_ports: ListeningPort[];
  fail2ban_active: boolean;
  warnings?: { port: number; service: string; rule: string; reachable: boolean; message: string }[];
};
export type JailRow = { name: string; banned: string[]; total_failed: number };
export type FailedByIp = { ip: string; attempts: number; last_seen: string };

export type KeyRow = {
  fingerprint: string;
  key_type: string;
  comment: string;
  keypair_name: string | null;
  authorized: boolean;
  opens_shell: boolean;
};

export type CronJobRow = {
  id: string;
  schedule: string;
  user: string;
  command: string;
  label: string;
};

export type TransferBundleInfo = { name: string; size: number; sha256: string; format: number; panel_commit: string };

export type TransferJournal = {
  id: string;
  done: string[];
  finished: boolean;
  discarding: boolean;
  discarded: boolean;
  skipped: Record<string, string>;
  ports: Record<string, number>;
  results: Record<string, string>;
  notes: string[];
};

export type TransferStatus = { id: string; arrived: boolean; journal: TransferJournal | null };

export type TaskState = {
  id: string;
  kind: string;
  status: "pending" | "running" | "succeeded" | "failed";
  started_at: string;
  finished_at: string | null;
  log: string[];
};

export type SiteMode = "port" | "folder";

export type CreateSite = {
  domain: string;
  mode: SiteMode;
  upstream_port?: number | null;
  folder_path?: string | null;
  force_www_redirect: boolean;
  issue_ssl: boolean;
  replace?: boolean;
};

export type UpdateSite = {
  mode: SiteMode;
  upstream_port?: number | null;
  folder_path?: string | null;
  force_www_redirect: boolean;
  issue_ssl: boolean;
};

export type CreateSiteResponse = { ok: boolean; task_id: string | null };

export type SiteStatus = {
  cert_exists: boolean;
  cert_not_after: string | null;
  days_remaining: number | null;
  covered_by?: string | null;
};

export type NginxCustomDirectives = {
  domain: string;
  directives: string;
  path: string;
};

export type RedirectRuleInput = {
  id: number;
  source_path: string;
  target_url: string;
  code: 301 | 302;
  match_mode: "exact" | "prefix";
};

export type SiteListEntry = {
  domain: string;
  kind: "site" | "app" | "panel-host" | "external";
};
