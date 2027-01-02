# Architecture

Bolt Panel is two programs on one Ubuntu server:

- **The panel** (`src/`): a Next.js 16 App Router app. It runs unprivileged as the `vps-panel` user on
  `127.0.0.1:10000` behind nginx and serves the UI, the server actions, a few API routes and the MCP
  server.
- **The agent** (`agent/`): a Rust (axum) service that runs as root. It is the only part that changes
  the system: nginx, systemd units, DNS, mail, certificates, the firewall, SSH, databases, backups and
  files.

Threat model, hardening and what goes in `.env`: [docs/SECURITY.md](SECURITY.md). Install, update,
rollback and recovery: [docs/DEPLOY.md](DEPLOY.md). Personal data: [docs/PRIVACY.md](PRIVACY.md).
This file covers how the parts fit and the rules the code relies on that those documents do not state.

The per-file reference lives in [docs/internals/](internals/): what every source comment used to say,
anchored to file and symbol. [docs/internals/README.md](internals/README.md) maps each source file to
the doc that describes it. Read the matching doc before changing a file; this page stays a summary.

## How the panel and the agent talk

- The agent listens on the Unix socket `/run/vps-panel/agent.sock` (`AGENT_SOCKET` in the panel's
  `src/lib/config.ts`, the same default in `agent/src/config.rs`). The panel's client is
  `src/lib/agent.ts`. Only calls a page waits on have a timeout (`QUICK_MS` 15 s, `READ_MS` 60 s,
  the privacy subject search 280 s, IPv6 status 15 s, zone IPv6 120 s). Uploads, imports, streams,
  deploys, certificate orders, folder sizes, git and image status and mail checks have none, because
  they legitimately run long. An agent stream is read at the browser's pace, and a closed socket settles
  the call.
- Every request carries `Authorization: Bearer <AGENT_TOKEN>`, compared in constant time
  (`agent/src/auth.rs`). The agent refuses to start with a token shorter than 32 characters.
- `agent/src/auth.rs` also reads the caller's `SO_PEERCRED`. When `vps_panel_uid` is configured, only
  uid 0 and the panel's uid are served, whatever the socket's group allows.
- Long operations return a task id at once. The agent records progress in `agent/src/ipc/tasks.rs`
  (see "Tasks"), and the panel reads it from the shared database (`src/lib/tasksDb.ts`) and streams it
  through `src/app/api/tasks/[id]/stream`.
- Both programs open the same SQLite file, `panel.db`, in WAL mode with a 5 s busy timeout
  (`agent/src/db.rs`, `src/lib/db.ts`). The panel owns the schema and runs its migrations on start;
  the agent writes the `tasks` rows, among others. Nothing touches the database during
  `next build` (`src/lib/accent.ts` returns its default there).

## Module map

### Panel (`src/`)

| Path | Role |
| --- | --- |
| `src/proxy.ts` | Next 16 proxy (the old middleware): per-request CSP nonce, redirect to `/login` without a valid token. Only a signature and type check. |
| `src/app/(auth)`, `src/app/(setup)` | Login, TOTP and first-run pages. |
| `src/app/(panel)/*` | One folder per page. Pages call server actions from `src/server-actions/`. |
| `src/server-actions/*` | Every state change from the UI. Each one checks the session itself. |
| `src/app/api/mcp/route.ts` | The MCP server (JSON-RPC 2.0). |
| `src/app/api/auth/refresh` | Refresh token rotation. |
| `src/app/api/files/{upload,download}` | Streams file bodies to and from the agent. |
| `src/app/api/terminal/exec`, `src/app/api/logs/[unit]/stream`, `src/app/api/tasks/[id]` | Streaming relays of agent responses. |
| `src/app/api/peer/*`, `src/app/api/snapshot-pull/[id]`, `src/app/api/server-snapshots/[name]/download` | My Networks and server snapshot transfer between servers. |
| `src/lib/auth.ts`, `src/lib/totp.ts`, `src/lib/rateLimit.ts`, `src/lib/crypto.ts` | Sessions, TOTP, login limits, password hashing. |
| `src/lib/csp.ts`, `src/lib/csrf.ts` | The one CSP policy list and the Origin check. |
| `src/lib/mcp/registry.ts`, `src/lib/mcp/tools/*`, `src/lib/mcpToken.ts` | MCP tool registry, tool modules and token storage. |
| `src/lib/networks/*` | My Networks: identity, signed requests, roster, heartbeat, shared DNS. |
| `src/lib/serverSnapshots/*` | One-time pull links, passphrase rule, relay. |
| `src/lib/housekeeping.ts` | Retention pruning of the audit log and login attempts. |
| `src/instrumentation.ts` | Starts the My Networks heartbeat and housekeeping in the server process. |
| `src/lib/audit.ts`, `src/lib/settings.ts`, `src/lib/db.ts` | Audit log, key/value settings, database handle. |

### Agent (`agent/src/`)

| Path | Role |
| --- | --- |
| `main.rs` | Subcommands: `serve` (default), `admin-reset --email`, `access-reset`. Startup recovery (see "Startup order"). |
| `auth.rs`, `config.rs`, `state.rs`, `error.rs` | Bearer and peer checks, configuration, shared state, error mapping. |
| `exec.rs` | The only way to run a program. |
| `fs_atomic.rs` | Atomic writes, ownership, permissions, symlink checks. |
| `validate.rs` | Shared name, subdomain, folder and ACME email checks. |
| `db.rs` | `panel.db` handle. |
| `ipc/tasks.rs` | Task tracker. |
| `nginx_template.rs`, `systemd_template.rs` | Renderers for vhosts and units. |
| `notify.rs`, `notify/agent_channel.rs` | Email, webhook and Telegram notifications; the agent webhook with its outbox. |
| `server_ip.rs` | The server's own addresses and private range checks. |
| `handlers/*` | One module per feature (apps, app_git, docker_apps, app_update_queue, sites, redirects, ssl, dns, dns_check, mail, mail_aliases, mail_check, mail_ip, mail_log, databases, postgres, backups, backup_schedule, backup_offsite, backup_space, files, firewall, ssh, terminal, cron, system, systemd, logs, diag, health, hostname, ipv6, nginx, nginx_custom, panel_access, privacy, privacy_subject, quick_install, server_reset, server_snapshots, swap, tailscale, tasks). `mail_schema.sql` and `pdns_schema.sql` are the mail and PowerDNS schemas. |
| `snapshot/*` | Whole-server snapshot export, import, merge and pull. |

## Panel request path

- **CSP.** `src/lib/csp.ts` holds the policy. `src/proxy.ts` adds a per-request nonce with
  `'strict-dynamic'` for pages; `next.config.ts` sends the same policy without a nonce for static files,
  the icon, the upload route and API routes. An inline script needs that nonce.
- **What the proxy skips.** `PUBLIC_PATHS` in `src/proxy.ts` (`/login`, `/totp`, `/api/auth/refresh`,
  `/api/mcp`) and the matcher's exclusions (static assets, `icon/`, `api/files/upload`). The upload route
  is excluded because the proxy would cut request bodies to 10 MB, so it checks the session and the
  Origin itself. Every mutating request that reaches the proxy gets the Origin check first; after it,
  every `/api/*` path and every POST carrying the `Next-Action` header pass with no session redirect,
  and those routes and actions check the session themselves (a GET with that header still gets the
  page session check). `src/proxy.ts` must stay next to `src/app`, or Next 16 never runs it.
- **The proxy is not the check.** `getSession` in `src/lib/auth.ts` reads the `sessions` table for
  revocation. Every server action and API route calls it (through `requireSession` or `requireAdmin`).
  A state-changing server action calls `requireAdmin`, with named exceptions: the sign-in and account
  actions in `auth.ts`, `users.ts` and `tailscale.ts` (which check `role === "admin"` themselves after
  `requireSession`), and the display-only app folders and comments (`appFolders.ts`,
  `appComments.ts`, any session). A new route or action without a check is open.
- **CSRF.** Cookies are `SameSite=Strict`, and `originRefusal` (`src/lib/csrf.ts`) accepts an `Origin`
  only when its host equals `Host`, `X-Forwarded-Host`, `PANEL_HOST`, `PANEL_HOST:10000`,
  `localhost:10000` or `127.0.0.1:10000`; any other is 403. A missing `Origin` passes; a malformed one
  is 400.

## Panel conventions

- **Every export of a `"use server"` file is a public POST endpoint.** Server-only helpers (for example
  `src/server-actions/_dns_ensure.ts`) use `import "server-only"` and no `"use server"`, so they cannot
  be called from a browser.
- **Actions return refusals instead of throwing them.** In a production build Next replaces a thrown
  action's message with a generic one, so the operator would never see the reason.
- **React 19 resets a form after a successful `<form action>`.** A form that must keep its values is
  submitted by hand, keyed, or re-synced from the result.
- `error.tsx` boundaries use `retry` (it was `unstable_retry` before Next 16.3).
- Streaming output (terminal, logs, downloads, uploads) goes through route handlers, because an
  action's result is serialised as a whole.
- `setSettingAction` only takes its allowlisted keys (`PLAIN_SETTING_KEYS`: `dns.ns_pair`,
  `panel.ip_allowlist`, `panel.session_ttl_minutes`), and checks each of them there. Settings with a
  validating action of their own (panel access list, timezone, upload limit, MCP keys, tab title, ...)
  must be saved through that action.
- Saving the panel access list refuses a list that would shut out the address making the request.
  `panel.ip_allowlist` entries must be an IP or CIDR with no leading zeros, because the agent writes
  them into fail2ban's `ignoreip`.
- **Upload route** (`src/app/api/files/upload`): streams the raw body with the file name in the query
  and sends `Expect: 100-continue`, so the agent can refuse before the body is sent (otherwise the panel
  races an EPIPE). The operator limit (`src/lib/uploadLimit.ts`) is checked against Content-Length and
  against the bytes counted, and a short body is never saved. The 5 GiB ceiling is shared by the agent's
  `MAX_UPLOAD_BYTES` and the vhost's `client_max_body_size` for `/api/files/upload`; change them together.
- Users (`src/server-actions/users.ts`): the Linux name pattern (`UNIX_NAME_RE`) matches the agent's
  `is_safe_unix_name`; you cannot delete yourself or the last admin (there is no role change action);
  an admin password reset revokes the target's sessions.
- Per-process state (peer rate limits and nonces, the DNS resolver, the geo cache) lives on
  `globalThis`, because route handlers can be loaded as separate module instances.
- `src/lib/networks/dns.ts` is one shared resolver that runs at most one `getaddrinfo` per name at a
  time: hung lookups once used up libuv's pool of 4 threads and stalled the whole panel.
- Nothing opens the database during `next build` (accent colour, tab title): opening it runs
  `applyMigrations`, which would run DDL against the live database. `instrumentation` runs only in the
  Node.js runtime, not during the build.

## Auth and tokens

What SECURITY.md lists (argon2id, cookies, TOTP, login limits, revocation) holds. In addition:

- **Sessions.** `issueSession` (`src/lib/auth.ts`) writes an access and a refresh row to `sessions`
  under one new `family` id. `src/app/api/auth/refresh` claims the old refresh row in a transaction
  (`UPDATE ... WHERE jti = ? AND revoked = 0` must change exactly one row) and inserts the new pair under
  the same family, so a refresh token works once and a replay gets 401. Logout calls
  `revokeSessionFamily`, which revokes every row of the sign-in. Remember me (30 days,
  `MAX_TTL_SECONDS`) is carried in both tokens, through TOTP and every refresh.
- **Half signed-in sessions.** After the password and before the TOTP code a session has `needsTotp`
  set; `requireSession` sends it to `/totp`, and API routes and account actions refuse it.
- **TOTP** codes are single use: `users.totp_last_step` stores the last accepted time step and is only
  moved forward (`UPDATE ... WHERE totp_last_step < ?` in `src/server-actions/auth.ts`), so a code for
  that step or an earlier one is refused.
- **Login limits** (`src/lib/rateLimit.ts`). A failed attempt is recorded before the password is
  verified, so parallel guesses all count. The per-account limit of 10 failures in 15 minutes does not
  lock out the owner: an address on the operator allowlist (`panel.ip_allowlist`), or one that signed
  in to that account within `KNOWN_ADDRESS_DAYS` (30), or in the same IPv6 /64 as one, keeps its own
  room. An unknown email
  still spends one argon2 verification against a dummy hash (`src/lib/crypto.ts`), so timing does not
  reveal which accounts exist.
- **Account changes.** Restarting TOTP enrollment is allowed only for an account without 2FA. A
  correct TOTP code revokes only the half signed-in pair it completes. A password change revokes every
  other session; an email change revokes all of them. The logout cookie delete must use the same path
  the cookie was set with, or the browser keeps it.
- **Admin seeding and reset.** `syncAdminFromEnv` seeds `ADMIN_EMAIL` / `ADMIN_INITIAL_PASSWORD` only
  while no admin exists. `vps-panel-agent admin-reset --email` (`agent/src/main.rs`) stores the new
  hash, clears 2FA and revokes every session in one transaction. `vps-panel-agent access-reset`
  empties the nginx access file (`agent/src/handlers/panel_access.rs`), reloads nginx and deletes the
  `panel.access_allowlist` setting, for an owner who locked themselves out.
- **Agent token** and **MCP token**: see "How the panel and the agent talk" and "MCP".

## MCP

`/api/mcp` (`src/app/api/mcp/route.ts`) speaks JSON-RPC 2.0: `initialize`, `tools/list`, `tools/call`,
`ping`; `GET` answers 405. Token storage, scopes, rate limits, annotations, auditing and the tools left
out of the read-only set are in SECURITY.md ("MCP server"). What the code adds:

- **Keys.** `src/lib/mcpToken.ts` keeps any number of named keys in the `mcp_keys` table: the SHA-256 of
  a random 32-byte token, its scope (`read` or `full`), its last 4 characters and the tools turned off
  for it (every tool is on by default). The single token of older versions (plaintext `mcp.token` or
  `mcp.token_hash`) becomes a key named "Default key" on first read. With no key, `MCP_TOKEN` from
  `.env` is a full-access fallback. No key at all answers 503; a wrong or missing one is 401, writes an `mcp.auth` audit row and counts
  toward the route's own in-process failure limit per client address (10, then 429). It does not touch
  the panel's `login_attempts`.
- **Arguments are not checked against `inputSchema`** by the route. Every tool validates its own
  arguments, enums included (see `src/lib/mcp/tools/mail.ts` and `ipv6.ts`).
- **No personal data in privacy tool errors.** Their error text goes to the audit log, so it must not
  repeat the email address or IP address that was searched for.
- The sites and domains tools must write the same `panel.db` rows as the `/domains` forms, so the two
  paths never disagree.
- **Client address** is `X-Real-IP` from nginx. That is safe only because the panel listens on
  127.0.0.1; do not expose port 10000.
- **Audit.** Each call writes `mcp.call` with no actor and the message `via=mcp ip=... scope=...`.
- **Registry** (`src/lib/mcp/registry.ts`). Tools come from the modules in `src/lib/mcp/tools/`. The
  registry refuses to load on a duplicate name, on an unknown name in any of `READ_ONLY_TOOLS`,
  `DESTRUCTIVE_TOOLS`, `IDEMPOTENT_TOOLS` and `OPEN_WORLD_TOOLS`, or on a read-only tool in the
  destructive or idempotent sets. Annotations: `readOnlyHint` from `READ_ONLY_TOOLS`;
  `destructiveHint` only for a non-read-only tool in `DESTRUCTIVE_TOOLS`; `idempotentHint` for read-only
  tools and `IDEMPOTENT_TOOLS`; `openWorldHint` from `OPEN_WORLD_TOOLS`. A read token sees and calls
  only read-only tools.
- **Never on MCP**, on purpose: switching AI commands to No limit, creating a cron job (it runs as root, so it is remote code execution;
  `src/lib/mcp/tools/cron.ts`), a backup run with custom `paths`, how many backups are kept, the copy
  outside the server and the backup password (`src/lib/mcp/tools/backups.ts`), SSH
  key and config writes (`src/lib/mcp/tools/ssh.ts`) and restarting or stopping system services
  (`src/lib/mcp/tools/services.ts`).

### The h2h-backend contract

The Human2Human backend connects agents to this MCP server and classifies every tool in
`h2h-backend/src/modules/agent/connectivity/mcp/bolt-panel-policy.ts`:

- `BOLT_PANEL_TOOL_POLICY` allows or denies each of the panel's tools by name.
- `BOLT_PANEL_READ_SCOPE` is the set of tools a read token must expose: the allowed tools plus
  `apps.git_status`, which h2h denies for now because its output can contain a repository URL with a
  password.
- h2h's `npm run check:bolt-panel-policy` (`test/bolt-panel-policy-unit.ts`) finds this checkout
  (a `vps-panel` folder at or above h2h-backend, or `VPS_PANEL_DIR`), parses every tool `name` in
  `src/lib/mcp/tools/*.ts` and the `READ_ONLY_TOOLS` array in `src/lib/mcp/registry.ts`, and fails
  unless the panel has exactly the tools the policy classifies (72 today) and `READ_ONLY_TOOLS` equals
  `BOLT_PANEL_READ_SCOPE`.

So adding, renaming or removing a tool, or changing `READ_ONLY_TOOLS`, needs the matching change in
`bolt-panel-policy.ts` (and the count in that test), and `READ_ONLY_TOOLS` must stay a
`new Set([...string literals])` for the parser to read it.

## Agent security invariants

SECURITY.md covers process isolation, app isolation, Docker publishing, the network surface and the
`dig` hardening in `mail_check.rs`. The rules below are the rest of what the code depends on.

### Running programs (`agent/src/exec.rs`)

- Programs are started with an argument vector. Nothing goes through a shell string, except the web
  terminal and app build scripts, which are root-only and admin-only by design.
- `AGENT_SECRET_ENV` (`AGENT_TOKEN`, `JWT_SECRET`, `ADMIN_INITIAL_PASSWORD`, `RESTIC_PASSWORD`) is
  removed from every child's environment; a child gets one only when its caller passes it explicitly
  (restic gets `RESTIC_PASSWORD` through `run_envs`).
- Children are `kill_on_drop`, so a dropped request kills its process. `run_with_input` writes stdin
  and reads stdout and stderr at the same time, so a large input cannot deadlock on a full pipe. After
  the child exits, output is drained for at most `DRAIN_AFTER_EXIT` (2 s), because a grandchild can hold
  the pipe open.
- `run_streaming_limited` puts the child in its own process group and on timeout sends SIGTERM, then
  SIGKILL, to the whole group.
- `GIT_ENV` is set for every git call: never prompt for credentials and give up on a stalled transfer.
- Output is decoded lossily; invalid UTF-8 never fails a call.

### Files written by root (`agent/src/fs_atomic.rs`)

- `write` creates a temp file with `O_EXCL` beside the target, fsyncs it and renames it over the target,
  so a reader never sees half a file and a planted temp name is not followed.
- `Dir` is an opened folder. Files in folders a less trusted user owns are read, written, moved and
  removed relative to it, so swapping the path meanwhile changes nothing. A symlink on the way is followed
  only when root owns it.
- `chmod` never follows a symlink; ownership changes never follow one either; `ensure_dir` applies the mode to
  every directory it creates instead of relying on the umask.

### Install and update scripts (`scripts/`)

- `common.sh` is shared by `install.sh` and `update.sh`: build, set the running panel aside, restart and
  watch, roll back, record the installed or failed commit, wait for running tasks. Both take the same lock.
- `vps-panel.socket` holds `127.0.0.1:10000`. `vps-panel.service` preloads `panel-socket.cjs`, which makes
  Next.js listen on the socket systemd hands over; without one it opens the port itself.

### Paths and names

- `validate.rs`: `validate_name` for app, site and database names; `is_safe_folder_path` for a static
  site folder, which must be its own folder under `/var/www` or `/srv/drive` and not the ACME webroot.
- File manager (`handlers/files.rs`): every path must fall inside one of `ROOTS`, which act as jails
  (some are browse-only), and must still be inside it after canonicalising. Nothing in or under a
  `PROTECTED` path can be written, and a protected path's ancestors and every top-level path cannot
  themselves be renamed, moved, deleted or created. `KEPT_DIRS` and the roots can have their contents
  changed but cannot be renamed, moved or deleted. Deleting moves the item to `TRASH_DIR` and writes its
  `meta.json` manifest first, so a crash never leaves an item without its origin; the trash keeps items
  for `TRASH_RETENTION_DAYS` (30). Uploads stream to a temp file, are capped at `MAX_UPLOAD_BYTES`
  (5 GiB) and must leave `MIN_FREE_BYTES` (1 GiB) free. Downloads canonicalise the final path, serve
  inline only types that cannot run script (never SVG or HTML), and send `nosniff`.
- Apps (`handlers/apps.rs`): `exec_start` must be one line with no control characters; env keys must
  match `[A-Za-z_][A-Za-z0-9_]*`; the source folder must be absolute with no `..`. These values end up
  in a systemd unit, so a newline or `=` would inject unit directives. Env files are rendered
  differently for systemd units and for Docker. A port of 0 in `panel.db` means the app was taken off
  its routing slot on purpose (`set_routing`): unassigning stops and disables the unit, and every start
  path refuses to start the app on its stale port.
- Git URLs (`is_safe_git_url`) refuse spaces and shell metacharacters. Docker image references and
  build paths are validated in `handlers/docker_apps.rs`; a build folder or Dockerfile that resolves
  outside the checkout is refused.
- Databases (`handlers/databases.rs`, `handlers/postgres.rs`): `RESERVED_USERS` and the system
  databases cannot be created, changed or dropped. MariaDB SQL imports are piped to the `mariadb` client
  with `client_guard` (`--sandbox`, or `--binary-mode` where that is missing) and `--local-infile=0`,
  so a dump cannot run client commands or send a server file to the database. Dropping a database
  first revokes every grant on it, table and routine grants included, because MariaDB keeps grants
  after `DROP DATABASE`. PostgreSQL runs
  `sudo -u postgres psql -X -v ON_ERROR_STOP=1` with the SQL on stdin, and identifiers pass
  `validate_ident`. An empty password means "generate one".
- Backups (`handlers/backups.rs`): backup paths must be inside the known roots; a restore only writes
  under `RESTORE_ROOT` (`/srv/drive/restores`), and the snapshot id must be a restic id or `latest`.
  Database dumps go to the root-only `/var/backups/vps-panel-db-dumps`; `panel.db` is copied with
  `VACUUM INTO` so the copy is consistent while the panel writes. Listing uses `--no-lock`; a run first
  clears stale locks with `restic unlock`; `forget` groups by host.
- Automatic backups (`handlers/backup_schedule.rs`) are off by default. One loop looks every minute: settings
  `backups.schedule` (what was chosen) and `backups.state` (when a time was last handled, the last result).
  One missed time or many are one backup. It starts nothing beside another task or a panel update.
- The copy outside the server (`handlers/backup_offsite.rs`) is no task: it resumes by itself, so updates do
  not wait for it. `backups::REPOSITORY` keeps it and backups apart, and a starting backup stops it.

### Apps, Git and builds

- Root runs git only in a bare mirror it owns, `MIRROR_ROOT/<app>.git` (`/var/lib/vps-panel-git`,
  `handlers/app_git.rs`). The working checkout is updated as its owner through `runuser ... env -i`,
  with that mirror added to the owner's `safe.directory`, so root never runs git hooks or config from a
  folder an app user can write.
- npm steps run as `apps` (`exec::run_streaming_as_user`, no shell) with `umask 022`, each bounded by
  `NPM_STEP_LIMIT`.
- `/srv/apps` belongs to `root:apps` and the home of `apps` is `/var/lib/vps-panel-apps`
  (`handlers/apps/folder.rs`, checked at every agent start, before each deploy or update and before a
  command in an app's folder).
- A deploy that fails puts back the unit, the env file, the build and the commit that ran before
  (`handlers/apps/previous.rs`). An app that was stopped is left stopped by Update all and started by its
  own Update (`handlers/apps/after_update.rs`).
- Before an update or a build, `ArtifactSnapshot` saves the current build output as a real copy and
  `node_modules` as hard links, and remembers the commit. When the pull, install, build, the command
  before restart, the restart or the start check fails, all of it is put back: the build, the packages
  and the checkout (`app_git::roll_back`), so the update stays offered. Files git does not hold (`.env`,
  uploads) are never touched. `recover_interrupted_builds` does the same at agent start when an update
  was cut off.
- An admin can set one approved command per Node app to run before the restart of an update
  (`apps.pre_restart_command`), usually its database migrations. No MCP tool reads or sets it.
- After a start the app must stay up `APP_STABLE_SECS` (10 s) to count as healthy.
- A Docker app must also answer an HTTP request with at least one byte, because the docker proxy
  accepts connections before the container is ready.
- Env files: a Node app's file is quoted for systemd's parser, a Docker app's is literal for
  `--env-file`, and a first Docker deploy rewrites a systemd-format file. `EnvironmentFile` overrides
  `Environment=`, so `PORT` in the env file is rewritten to the assigned port.
- Start means enable and start, stop means stop and disable, restart also enables. Operator actions run
  `systemctl reset-failed` first.
- `npm install` runs without the app's env (`NODE_ENV=production` would skip devDependencies); the
  build gets the app's env. Env keys are checked again there because they are spliced into the script.
- A re-deploy never switches runtime. Delete is refused (409) while one of the app's tasks runs, so
  the operator waits for it. Wipe only touches a folder of the app's own under `/srv/apps`.
- Build snapshots live outside the source tree with a completeness marker; only a complete snapshot is
  restored, and only when the live build output is broken.
- Docker images are tagged `vps-app-<name>:current`, `:previous` and `:build`; a user image reference
  that is a bare one-part name starting with `vps-app-` is refused, as is one that could start with `-`
  or carry `%` or `$` (`validate_image`). Builds use
  `--pull`. A failed update is rolled back to `:previous`. Volumes belong to an app by the
  `vps-panel.app` label, not by name.
- Git mirrors are setgid and group shared on every directory. `safe.directory` goes in the owner's git
  config because `upload-pack` drops `-c` options.
- One deploy or update per app at a time: a second one is refused while the first runs. "Update all"
  runs as one in-memory queue (`handlers/app_update_queue.rs`) and skips an app that is already busy.

### Firewall and SSH

- `handlers/firewall.rs`: before ufw is enabled the real sshd ports are allowed, so enabling it cannot
  lock the owner out; when only a rule for some addresses or one network card lets SSH in, the owner is
  asked first (409). Closing an SSH, 80 or 443 port needs `force` (otherwise 409). The policy file only
  writes the jails in `KNOWN_JAILS` (`sshd`, `postfix-sasl`, `dovecot`) and drops `RETIRED_JAILS`. An
  unban goes only to a jail fail2ban is running (`require_running_jail`), because names such as
  `logtarget`, `dbfile` and `loglevel` are fail2ban commands, not jails. The fail2ban policy is written to
  `/etc/fail2ban/jail.d/zzz-vps-panel-policy.conf` so it sorts last and wins. The operator allowlist
  (`panel.ip_allowlist`) is mirrored, normalised, into the dovecot jail's `ignoreip`
  (`sync_operator_ignoreip`), so the owner's mail clients cannot get them banned.
- `handlers/ssh.rs`: panel settings live in `/etc/ssh/sshd_config.d/00-vps-panel.conf`, which sorts
  first, so its values win (sshd keeps the first value it reads). A change that would lock out every
  login, in the config or in the authorised keys, is refused without `force`. A port change opens the
  new port in the firewall before it closes the old one. `sshd -t` must pass before a config is
  applied. Files under `~/.ssh` are read with `read_user_file` and written through `Dir`, one change at a
  time (`lock_key_files`), and a key pair name must match
  `KEYPAIR_NAME_RE` and not be one of sshd's own file names (`authorized_keys`, `config`, ...).
- sshd may be socket activated: a port change then regenerates the socket unit, and `sshd -T` needs
  the privilege separation directory to exist. Old `Port` lines are commented out, not deleted.
  `authorized_keys` reads refuse a user's symlinks and do not treat non-UTF-8 content as empty. A pasted key line
  may not contain a newline; a generated key's comment is `<name>@<user>`.
- fail2ban `jail.d` sort order is `zz-vps-panel.conf`, then `zz-vps-panel-operator.conf`, then
  `zzz-vps-panel-policy.conf` (`-` sorts before `.`), then `zzz-vps-panel-sshd-port.conf` (the sshd
  jail's ports, `SSHD_JAIL_PORT_PATH` in `handlers/ssh.rs`). The operator `ignoreip` targets the `[dovecot]`
  section because a jail's own `ignoreip` wins over `[DEFAULT]`. Unban all restarts fail2ban; a policy
  save reloads it.

### DNS and mail

- `handlers/dns_check.rs`: a name server host from a delegation is asked only if it is a valid host
  name, and only at a public address or one of this server's own (`may_ask`), so a crafted delegation
  cannot make the agent query internal addresses or pass an option to `dig`.
- `handlers/mail_check.rs`: lookups go to fixed public resolvers with `+time=2 +tries=1`; argument
  rules are in SECURITY.md.
- `handlers/mail_ip.rs`: Postfix's own config is the state. Edits are ordered so Postfix is never left
  half changed, and undo goes back through `postconf`.
- `handlers/dns.rs`: CNAME rules are enforced before writing, the zone is reloaded after a change, and a
  zone's IPv6 choice is stored in PowerDNS domainmetadata under the kind `X-VPS-PANEL-IPV6`.
- `handlers/dns.rs` never deletes user-added records, except this server's own AAAA when IPv6 is
  removed from a zone; an AAAA that points elsewhere is never touched. In SPF only this server's `ip6:`
  term comes and goes; a range or a term that refuses the address is the operator's. Every field is
  validated before anything is written, and certificate renewals must not change a zone.
- `handlers/mail_ip.rs`: IPv6 is used for sending only from the published address and only after the
  live check passes, or with `force`. Domains whose SPF lacks this server's `ip6:` are held to IPv4
  (`smtp-ipv4only`). The source address is pinned through the `$vps_panel_smtp_bind_address` parameter,
  an operator-set address is never touched, the inline table lives in `main.cf`, and `APPLY_LOCK`
  allows one change at a time.

### Web, certificates and privacy

- `handlers/sites.rs`: a vhost change is rolled back to the previous file when `nginx -t` fails. Force
  www is refused when the `www` name already has its own vhost, and a site for a name another site
  already serves through Force www is refused, as is a name another nginx file or an app serves. Port 10000
  and folders with private files of the server are refused. `replace` swaps the vhost in one step and puts
  the old one back if nginx refuses the new one. The panel's own host cannot be added as a site and its
  vhost cannot be deleted. `handlers/redirects.rs` only renders what the
  panel stored.
- `handlers/ssl.rs`: one ACME order at a time per certificate primary name (`cert_order_lock`); the certificate and key are installed
  together; an ACME order has a timeout; the ACME account is saved for reuse; mail SNI maps follow the
  certificates.
- Certificates: a renewal retries without names that failed validation (other than the primary); a
  first order fails as a whole. The renewal loop skips certificates nothing uses. The Postfix SNI map
  embeds the PEM (`postmap -F`), so a daily check rebuilds it after renewals done outside the panel. The
  mail certificate is the latest-expiring one whose SAN list matches, and a mail database error is never
  read as "no tenants". The ACME account is saved because Let's Encrypt allows only 10 new accounts per
  3 hours.
- Sites: a change waits while a certificate order for that site runs; a proxy to nginx's own port 80 or
  443 is refused; a clash on the `www` name is checked against the vhosts on disk. `issue_ssl: false`
  never drops working HTTPS; only `remove_ssl` does. Redirect rules use a strict character set, a rule
  that redirects to itself is refused, and the include glob stays in place permanently.
- Custom nginx directives (`handlers/nginx_custom.rs`): free text per site or app domain in
  `vps-redirects/<domain>/custom.conf`, so the same include glob puts it in the domain's server blocks.
  The text is read the way nginx reads it, and only directives on the `ALLOWED` list are taken, so it
  cannot close the server block, add names or ports, or make nginx open files as root; a save that fails
  `nginx -t` is rolled back and nginx is not reloaded. Removed with the domain's vhost.
- nginx (`handlers/nginx.rs`): `ensure_http_defaults` sets `server_names_hash_bucket_size` to 128,
  because names longer than 46 characters fail otherwise. The first-line markers
  (`# vps-app:<name>`, `# vps-site:<domain>`, `# vps-panel-host:`) and the Sites file name
  `site-<domain>` decide ownership: delete removes an app vhost only when its first line carries that
  app's marker. `panel_access` always allows localhost, and
  vhosts that include its file fail `nginx -t` without it, so `ensure_file` runs at startup.
- Privacy logging: `nginx.conf`'s own `access_log` is commented out with a marker and declared again in
  a drop-in (otherwise every request is logged twice). Turning masking on writes our file first, turning
  it off writes `nginx.conf` first. The nginx IP mask matches `privacy::mask_ip`.
- `agent/src/nginx_template.rs`: `/api/peer/`, `/api/snapshot-pull/` and `/api/transfer-pull/` bypass the
  panel IP allowlist
  (other servers must reach them), accept only plain request paths, and rely on the signature or
  one-time link checks in the panel.
- Privacy (`handlers/privacy.rs`, `handlers/privacy_subject.rs`, `handlers/nginx.rs`): masked logging
  formats; erasing a person from logs writes a cleaned copy and swaps it in with `RENAME_EXCHANGE`, then
  sends USR1 to nginx so it reopens its logs; the searched value is never passed to a shell.
- `agent/src/notify.rs`: SMTP and webhook secrets reach `curl` through a config on stdin (`-K -`) or a
  temporary config file, never on argv. An agent webhook message waits in `notify_outbox` with its
  idempotency key until it is delivered, so it survives a restart. `notify_state` keys each condition so a repeat is not sent
  twice.

### Snapshots and My Networks

- `agent/src/snapshot/*`: tar, then zstd, then age with a scrypt passphrase; import refuses a work
  factor above `MAX_LOG_N` (20). What is included is the fixed plan in `snapshot/plan.rs`, not a user
  list. Snapshot names must match the stem pattern, the passphrase must pass the rule in
  `src/lib/serverSnapshots/passphrase.ts` and travels on stdin, never argv.
- A pull link (`src/lib/serverSnapshots/links.ts`) is one-time but resumable. Its secret is in the URL
  fragment, is sent as `Authorization: Bearer`, and only its hash is stored. The first client id binds
  the link; it then serves Range requests until it expires, the client sends DELETE ("done"), or 3 times
  the file size has been served (`MAX_SERVED_FACTOR`). `MAX_LINK_FAILURES` (10) wrong secrets revoke
  the link. Only HEAD, GET and DELETE are served.
  The relay sends `Cache-Control: no-transform`. The pulling side uses `curl -C - --fail` with
  `If-Range` on the ETag and the secret on stdin.
- `src/lib/networks/*`: servers sign each request and each response with Ed25519 (`x-vpsnet-*`
  headers, `src/lib/networks/peer.ts`); a request more than `MAX_SKEW_MS` (60 s) off or with a nonce
  already seen is refused; bodies are capped at `MAX_BODY` (64 KiB); the network's owner signs the
  roster and members check that signature (`src/lib/networks/store.ts`).
- `node-identity.key` sits next to `panel.db` with mode 0600; a new key means joining every network
  again. On join the owner fetches `/api/peer/identity` at the given address and checks the key. A
  roster or removal notice is accepted only when signed by the pinned owner key and newer than the one
  held. A dissolved network's last member list is kept for 90 days.
- **Snapshot import** is journaled so it can resume or be discarded. Per-install secrets (`.env`, the
  agent token, the restic key, SSH host keys, Tailscale node state) are never included, and a snapshot
  is trusted like a backup. After import PowerDNS rediscovers zones and its cache is purged; the panel
  hostname's own records are kept; root SSH keys are added, never replaced; discard drops only the
  accounts its `users.sql` created. Snapshot files are root-only and never inside Drive or the restic
  repository. Containers are paused while their volumes are copied, with a marker file so a restarted
  agent unpauses them.
- `snapshot/mod.rs` keeps `#![allow(dead_code)]` on purpose: it works around a rustc 1.95 ICE in
  `check_mod_deathness`, and parts of the format are only read by import.

### Host integration

- The agent's systemd unit must not get `ProtectHome` or `ReadWritePaths` sandboxing: a private mount
  namespace would keep mounts made from the web terminal from ever reaching the host. Its `UMask=0007`
  is why `ensure_dir` sets the mode of each directory it creates.
- The ACME webroot sits outside `/var/lib/vps-panel`, so `www-data` never needs the `vps-panel` group,
  which can read the agent token.
- The `/api/peer/` and `/api/snapshot-pull/` nginx locations also exist in
  `scripts/nginx/panel.conf.template` and in the `update.sh` backfill; keep the three in step.
- Files: a replaced file keeps its mode and owner (rwx bits only, never setuid); new items inherit the
  parent's owner; nothing can be created in `/`; restore resolves the original folder again; a
  cross-device move to the trash is refused when space is short; `.vps-panel-upload.<uuid>.tmp` part
  files older than a day are removed; the download `filename*` is RFC 5987 encoded.
- MariaDB: grant names are escaped because `_` and `%` are LIKE wildcards, and revoke tries both
  spellings. The client gets `EDITOR=true` (closing the `\e` route) and none of the agent's secrets.
  The 10.11.8+ sandbox comment is stripped for older clients, and a dump that only says `USE` gets its
  database created first.
- PostgreSQL: when `template1` is not UTF8, a database is created from `template0` with `C.UTF-8`; `ALTER DEFAULT PRIVILEGES FOR ROLE`
  names the owner; `DROP ROLE` is preceded by `REASSIGN OWNED` and `DROP OWNED` in every database;
  `DROP DATABASE ... WITH (FORCE)`.
- Backups: restic exit code 3 (some files unreadable) still continues to forget and prune. The dump
  folder moved out of `/var/lib/vps-panel` because the panel user could swap it. `ensure_repo` tells a
  missing repository apart across restic 0.16 and 0.17 exit codes. Restored files keep their owners.
- Terminal: env files are sourced as root before `runuser`; output is NDJSON frames; nginx buffering is
  off for the stream. Cron: `%` is escaped, the user must exist and every field is validated. `systemctl`
  calls pass `--` before unit names.
- The Tailscale auth key is passed in a file, never on argv. The swap file is root-only from the start.
  The hostname change also writes a cloud-init drop-in and the `/etc/hosts` 127.0.1.1 line.

## Tasks, ordering and concurrency

- **Tracker** (`agent/src/ipc/tasks.rs`). A task's log keeps its first `LOG_HEAD_LINES` and last
  `LOG_TAIL_LINES` lines, each cut at `LOG_MAX_LINE_BYTES`, is
  broadcast live to subscribers, and is flushed to `panel.db` every `LOG_FLUSH_INTERVAL` (2 s) and at the
  end. Finished tasks are pruned after `TASK_RETENTION_DAYS` (30).
- **Mutual exclusion** is by task `kind`: handlers check `live_task_id`, `any_live_kind` or
  `any_live_with_prefix` before starting, so two runs of the same job, or two jobs on the same app or
  certificate, never overlap. A handler that adds a long job must pick a kind that makes this work.
  Kinds are compared exactly where a prefix would catch a sibling (`apps.update:shop` and `shop-test`,
  `example.com` and `example.com.au`).
- A finished task's stream is replayed from the database. A subscriber that lags behind the broadcast
  gets an `error` event, and the panel then polls `GET /tasks/:id`.
- **Startup** (`agent/src/main.rs`): before the socket opens, every task row still pending or running
  is marked failed (`sweep_interrupted`), except self-updates. Self-update rows are then settled in the
  background by `system::finalize_self_update` from the transient unit's result, and
  `recover_interrupted_builds` restores interrupted builds.
- **Self-update** (`handlers/system.rs`) runs in a transient `systemd-run` unit, so it survives the
  agent restarting under it. It refuses to start while any task runs or while an update unit is still
  active.
- **Panel host change** (`handlers/system.rs`): rewrites `.env` with `COOKIE_SECURE=0` first so login
  keeps working over HTTP; if writing `.env`, the Postfix and Dovecot host settings or the panel vhost
  fails (including `nginx -t`), all of them are put back. `COOKIE_SECURE` becomes 1 only once a
  usable certificate is in place (newly issued, or a still valid one on disk when the order fails).
  The vhost takes `default_server` only when no other vhost has it, and the panel restart is scheduled
  5 s later through a systemd timer, so the task can finish reporting.
- **Web terminal** (`handlers/terminal.rs`, `src/app/api/terminal/exec/route.ts`): `bash -lc` as root
  with no jail, admin only. The audit row is written before the command is sent. The shell runs in its
  own process group with a timeout and a line cap, stdin from `/dev/null` and `TERM=dumb`. A command run
  as another user goes through `runuser`, and the agent's secret variables are removed from its
  environment. An env file to source must be
  an absolute path without `..`, since it is read as root.

## Deploy notes that matter to code

- The panel runs with `next start`. `output: "standalone"` is not set: Turbopack ignores it.
- The panel's systemd unit allows writes only to `/var/lib/vps-panel`, `/var/log/vps-panel` and
  `/opt/vps-panel/app/.next`; code that writes anywhere else belongs in the agent.
- Updates and rollback: [docs/DEPLOY.md](DEPLOY.md).
