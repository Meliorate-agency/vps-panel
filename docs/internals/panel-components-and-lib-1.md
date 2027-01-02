# Panel components and lib, part 1

This is the per-file reference for the shared components under `src/components/` from `Table` through `TypedConfirmButton` plus `page.module.css`, `src/instrumentation.ts`, and the panel library under `src/lib/` from `accent.ts` through `mailboxDomains.ts`, including the MCP registry, its tool modules under `src/lib/mcp/tools/` and `src/lib/mcp/types.ts`. It holds what the source comments in these files used to say before they were removed from the code: purpose, the reason behind each choice, contracts with the agent, the database and other files, exact values, failure modes, security reasoning and CSS reasons. `docs/INTERNALS.md` is the overview; read it first for how these pieces fit together.

## `src/components/Table/Table.module.css`

Styles for the shared `Table` component.

- `.wrapScrollX`: mobile-only (`@media (max-width: 768px)`) inner horizontal scroll, opt-in through the Table `scrollX` prop (`true`). It keeps the card's purple background pinned to the viewport width while the table inside scrolls, instead of the page-level scroll the table would otherwise force. `backdrop-filter` on `.wrap` already makes `.wrap` a containing block for fixed descendants, so popovers in such a table MUST be portaled to `document.body` to escape.
- `.wrapScrollXAlways`: used for `scrollX="always"` (and `"content"`): tables whose columns need more room than the content area at any width (open ports, the audit log's message) scroll inside their card instead of squeezing every column.
- `.wrapScrollY` and `.wrapScrollY .table thead th` (sticky, `top: 0`, `z-index: 1`): used for the Table `maxRows` prop; the card is the scroll port and the header stays put, so a long list (open ports) does not run down the whole page.

## `src/components/Table/Table.tsx`

The shared data table: a header row from `columns`, one row per entry of `rows`, an empty-state box (`empty`, default `"Nothing here yet."`) when there are no rows, and `-` in a cell whose value is missing.

### `Props`

- `rowKey`: optional stable key per row. Pass it for tables whose rows contain inline editors or popovers (`EditMailboxRow`, `EditRecordRow`): without a stable key React reuses row DOM by index when rows are reordered or filtered, snapping open editors onto the wrong row. Without it the index is the key.
- `layout`: set to `"fixed"` when one column may contain unbounded text (for example DNS TXT records, log lines). The default `"auto"` lets the browser grow columns to fit content, which can push neighbours off the side of the viewport.
- `scrollX`: `true` enables mobile-only horizontal scroll inside the purple card itself (the `.wrap` div) instead of letting the table push past the viewport. It is only safe on tables whose cells contain NO popovers with `position: absolute`: `.wrap` becomes a clipping and stacking context and traps absolutely positioned descendants. For tables that DO have popovers (apps, mailboxes), set it true AND portal the popover to `document.body` to escape the clip. `"always"`: scroll at any width, and never squeeze the columns below their declared widths (the table gets `minWidth: minTableWidth(columns)`). `"content"`: scroll at any width, but only once the columns have shrunk to their content (nowrap cells set how far).
- `maxRows`: show at most this many rows and scroll inside the card for the rest, with the header pinned (long lists like the firewall's open ports). Rows differ in height, so this is an estimate: tall rows show fewer. The cap applies only when `rows.length > maxRows`; the card then gets `maxHeight: HEAD_PX + ROW_PX * maxRows`.

### `ROW_PX`, `HEAD_PX`, `COL_PX`

`ROW_PX = 44` and `HEAD_PX = 37` are one row and the header, in px, for the `maxRows` estimate. `COL_PX = 120` is the room counted for a column that declares no width in the `scrollX="always"` sum.

### `minTableWidth`

The width a table needs before its columns start squeezing: without it `width: 100%` just shrinks every column to fit the card and nothing scrolls. It sums each column's `width` when that ends in `px`, else `COL_PX`.

## `src/components/TaskProgress/TaskProgress.tsx`

Live view of one task's log: streams `/api/tasks/<id>/stream` (server-sent events) and falls back to polling `/api/tasks/<id>`.

### `MAX_LINES`

`6500`: lines kept in the view; older ones scroll out.

### `TaskProgress`

- `streamNote` is set only when both the stream AND the polling fallback are unreachable. It is rendered in place of `"(waiting for output...)"` so the UI never pretends a task is pending when it simply lost sight of it. Its text is "Lost connection to the task stream. Check the Tasks page for the outcome."
- `atBottom` (ref) records whether the log is scrolled to its end (within 24 px). New lines follow only then, so scrolling up to read an error is not yanked back down by the next line.
- `shownTask`: a new task in the same place (a second Install or Apply; most callers pass no React key) resets to an empty log, `"pending"` and no note, instead of the last task's lines with the new ones appended. The reset happens during render.
- Fallback (`pollState`): the SSE path can die without a `done` event: the proxy forwards an agent error as an `error` event, or the connection drops. On `es.onerror` (once, guarded by `fellBack`) it polls the persisted task state until it is terminal, every 2000 ms; a failed fetch is retried up to 3 times (2000 ms apart) before `streamNote` is set. Each poll replaces `lines` wholesale: the DB log is the authoritative full transcript, so a partial stream plus a full fetch cannot duplicate lines. When falling back, the pending batch is dropped for the same reason.
- Batching (`batch`, `flush`): lines are added in batches, flushed 100 ms after the first line of a batch. One state update per line copied the whole log for every line, so watching a chatty build slowed the browser to a crawl. The agent keeps at most the first 1000 and last 5000 lines of a log; the view keeps the same order of size (`MAX_LINES`).
- On `done`, the pending batch is flushed first, so the log is whole when the status changes, then `onComplete` is called (through a ref) for `succeeded` or `failed`.

### `stripQuotes`

Removes one pair of surrounding double quotes from an SSE `status` or `done` payload.

## `src/components/Topbar/ServerClock.tsx`

### `ServerClock`

A live wall clock for the server, rendered in the operator-chosen time zone (set in `/settings`, Panel timezone; default UTC). The server renders the initial tick value (`initialServerMs`, from `Topbar`), then the client takes over with `setInterval(..., 1000)`. It keeps a drift offset (`initialServerMs - Date.now()`) against the client's clock, so the displayed time still tracks the server when the operator's laptop is skewed or in a different time zone.

- Format: `Wed 27 May, 16:42:03 CEST` (date, time with seconds, zone abbreviation; `en-GB`, 24-hour). There is deliberately no "live indicator" pulse: the seconds ticking is sufficient visual feedback. The title reads `Server time (<timezone> · <abbr>)`.
- `fmts` (the three `Intl.DateTimeFormat`s) is rebuilt when the `timezone` prop changes: the operator saved a new zone, the layout re-renders and passes the new prop in.
- The first server-render frame is skipped (an empty `aria-hidden` span while `now` is null) to avoid a hydration mismatch: the server cannot predict client tick timing. One empty frame is fine (the CSS `min-width` reserves the space).

### `zoneAbbr`

The zone formatter outputs something like `"27/05/2026, CEST"`. It takes the `timeZoneName` part from `formatToParts` (the zone abbreviation) regardless of locale variation, or `""`.

## `src/components/Topbar/Topbar.module.css`

Styles for the top bar, the server clock and the update button and its popover (the popover classes are also used by the git status popover on `/apps`).

- `.serverClock`: the top-left server clock. Muted lavender: visible but never competes with the page title underneath. Mono digits (`.serverClockTime`: `var(--mono)`, `tabular-nums`) so the seconds ticking does not reflow the text. `min-width: 200px` reserves the line's footprint to avoid layout shift on the initial hydration frame. On phones (`max-width: 768px`) the min width drops to 0 and `.serverClockDate` and `.email` are hidden.
- `.updatePop` background: uses the SOLID elevated background `var(--bg-elev-solid)`. `--bg-elev` used to be `rgba(20,14,36)` (no alpha), which most browsers normalise to transparent, so the panel sections behind bled through. It is now opaque too, but the portaled popover (`GitStatusBadge` on `/apps`) sits on top of other folder cards on mobile, so it keeps asking for the surface that is opaque by contract.
- `.updatePop` `z-index: 9999`: z-index applies inside the popover's stacking context. The git status popover on `/apps` is portaled to `<body>`, so this also wins against any sibling card. The topbar update popover (not portaled) is in the topbar's stacking context, which is already above the scrollable content area.
- `.popError`: raw command output (a failed `git fetch`): wraps inside the popover and scrolls past a few lines (`max-height: 140px`) instead of growing it.

## `src/components/Topbar/Topbar.tsx`

### `Topbar`

The top bar: hamburger, server clock, spacer, update button, the signed-in email and the Sign out form (`logoutAction`). It captures the server's wall clock at render time (`initialServerMs = Date.now()`); the client `ServerClock` computes drift against its own clock so the displayed time tracks the server even when the operator's machine is skewed or in a different time zone.

## `src/components/Topbar/UpdateButton.tsx`

The topbar "System update" button and popover: checks the panel's git checkout against origin (`checkUpdateAction`) and starts the update task (`triggerUpdateAction`, which runs `git pull --ff-only`, then `bash scripts/update.sh` to rebuild the Rust agent and the Next.js panel, then restarts `vps-panel-agent` and `vps-panel`), then navigates to `/tasks/<id>`.

### `statusFromCheck`

Maps a check result to a status: a failed action or a `fetch_error` is `error`; ahead and behind both above 0 is `diverged` (`git pull --ff-only` would refuse; the popover says to resolve manually on the server and re-check, and Install is disabled); behind above 0 is `available`; otherwise `up_to_date`.

### `UpdateButton`

- The check runs exactly once on mount (`checkedOnce` ref guards against a second effect run); the user can re-check manually from the popover.
- Outside-click closing of the popover is skipped while the install-confirm modal is open: the modal's own backdrop click owns dismissal, and its overlay must not register as "outside" and yank the popover shut too.
- When already up to date, the primary button reads "Rebuild anyway": running it still does a no-op `git pull` and a fresh rebuild. The confirm text says it takes about 5 to 15 minutes, redirects to the task page for the live log, and that a refresh may be needed once the panel restarts.

## `src/components/TypedConfirmButton/TypedConfirmButton.module.css`

Styles for the typed-confirmation delete dialog.

- `.dialog` uses `position: fixed; inset: 0; margin: auto` to center in the viewport. `globals.css` resets `* { margin: 0 }`, which wipes the user-agent `dialog { margin: auto }` that normally centers a `showModal()` dialog; without this the dialog sits at the top-left corner.

## `src/components/TypedConfirmButton/TypedConfirmButton.tsx`

A destructive-action button that opens a modal `<dialog>` and only enables its confirm button once the user has typed a phrase.

### `Props`

- `trigger`: text or node on the trigger button (the one users see in the table).
- `triggerClassName`: class for the trigger (for example `styles.btnDanger`).
- `title`: the modal heading.
- `resourceName`: the identifier the user is deleting, shown in a code chip.
- `description`: body copy explaining the consequences.
- `phrase`: the word the user must type, case-sensitive. Defaults to `DELETE`.
- `confirmLabel`: the confirm button label (default `"Delete"`).
- `pendingLabel`: the pending label for the confirm button (default `"Deleting..."`).
- `action`: the (already bound) action to run when the typed phrase matches. A refusal comes back as `{ ok: false, error }`: the dialog stays open and shows it.

### `onSubmit`

The dialog closes only when the action went through. It used to close whatever happened, so a refused delete looked done (or ended on the error screen). A returned `{ ok: false }` or a thrown error is shown in the dialog (`role="alert"`) and the dialog stays open.

## `src/components/page.module.css`

The shared page styles (header, sections, form rows, inputs, buttons, notices, code chips, log box, back arrow) used across panel pages and components.

- `.btnDanger:disabled` (`opacity: 0.5`, `cursor: not-allowed`) matches `.btn` and `.btnGhost`, which have always had it. Without it a disabled destructive button looked identical to a live one, and still lit up on hover, so "Delete" read as clickable with nothing selected.

## `src/instrumentation.ts`

Also starts the server transfer driver (`startTransfers`, every 5 s; [panel-transfer.md](panel-transfer.md)).

### `register`

Runs once when the panel's server starts. It starts the My Networks heartbeat (`startHeartbeat` from `lib/networks/heartbeat`: every 10 s this server pings the others in its networks) and the daily clean-up of expired sessions and old login attempts (`startHousekeeping` from `lib/housekeeping`). It does nothing during `next build` (`NEXT_PHASE === "phase-production-build"`) and runs only in the Node.js runtime (`NEXT_RUNTIME === "nodejs"`). Both modules are imported dynamically.

## `src/lib/accent.ts`

Server-only reads of the panel's appearance settings (theme, saved themes, tab title) from the settings table.

### `THEME_SETTING_KEY`, `THEME_LIBRARY_SETTING_KEY`, `ACCENT_SETTING_KEY`

- `THEME_SETTING_KEY = "panel.theme"`: the settings-table key holding the operator's theme config, as JSON.
- `THEME_LIBRARY_SETTING_KEY = "panel.themes"`: the key holding the saved-theme library, as a JSON array.
- `ACCENT_SETTING_KEY = "panel.accent"`: the key this feature originally shipped with, a bare `#rrggbb`. It is still read as a fallback so an install that saved an accent before the dials existed keeps its colour. `parseThemeConfig` accepts a bare hex directly.

### `getThemeConfig`

The stored theme config, or the shipped default (`DEFAULT_CONFIG`, copied). Never throws.

- During `next build` (`NEXT_PHASE === "phase-production-build"`) the panel database must not be touched at all. `scripts/install.sh` and `scripts/update.sh` both build ON the VPS as the `vps-panel` user, with `/var/lib/vps-panel/panel.db` readable and the service still running, and opening the database runs `applyMigrations()`. Any route prerendered at build time would therefore issue DDL against the live database just to pick a colour. So the read is skipped; the default is fine for a build-time snapshot, and `/login` is `force-dynamic` so it re-reads per request anyway.
- At runtime a missing or unreadable database (a half-finished install, a bad `PANEL_DB_PATH`) must not take down every page in the panel, so a throw falls back to the shipped default.
- Order: `panel.theme`, then the legacy `panel.accent`, then the default.

### `getTabTitle`

The browser tab name (Settings > Appearance, `lib/tabTitle.ts`). The root layout reads it for every page, so it never throws (falls back to `DEFAULT_TAB_TITLE`) and stays out of the database during `next build`, for the same reasons as `getThemeConfig`.

### `getThemeLibrary`

The operator's saved themes. Only the settings page needs these: the root layout renders the ACTIVE theme, which is a plain config in `panel.theme` and does not depend on the library at all. Never throws (returns `[]`), same reasoning as `getThemeConfig`.

## `src/lib/agent.ts`

`agent.transfers.*` wraps the agent's `/transfers/*` routes ([panel-transfer.md](panel-transfer.md)).

The panel's typed client for the Rust agent: HTTP over the agent's Unix socket (`config.agentSocket`) with `Authorization: Bearer <config.agentToken>`, JSON in and out. The `agent` object groups one method per agent route; the types below it describe the agent's responses and request bodies.

### `AgentError`

Thrown for any agent status of 400 or more (`status`, raw `body`; message `agent <status>: <body>`), for a non-JSON body (status 500, `non-json response: <first 200 chars>`) and for a timeout (status 504).

### `RequestOptions`

`timeoutMs`: give up after this long: the request is closed and the call rejects with an `AgentError` (status 504, `the agent did not answer <METHOD> <path> within <n> s`). No limit when left out.

### Timeout constants

Limits for the reads that pages make on every load. Without one, a handler that hung in the agent (a stuck `systemctl`, `df` on a dead mount, a database that stopped answering) held the page until nginx gave up after 300 s. Both general limits (`QUICK_MS` and `READ_MS`) are far above what the answer honestly takes, on a loaded server too. Nothing that works for long has one: uploads, imports, streams, deploys, certificate orders, the folder sizes, the git and image status checks and the mail checks.

- `QUICK_MS = 15_000`: answered without running anything (`/health`, `/tasks`).
- `READ_MS = 60_000`: lists and status reads (a few local commands, files or queries).
- `SUBJECT_SEARCH_MS = 280_000`: the personal data search reads through log files and can take minutes. Just under the 300 s after which nginx gives up, so the operator reads the panel's message instead of a gateway error.
- `IPV6_STATUS_MS = 15_000`: `GET /ipv6/status` reads the network interfaces and may resolve the panel hostname's AAAA record. Short, because the settings and domains pages wait for it.
- `ZONE_IPV6_MS = 120_000`: `GET /dns/zones/{name}/ipv6` runs live DNS lookups (the name servers over IPv6, reverse DNS) that take seconds each and can time out one by one.

### `buildPath`

Appends the query, skipping `undefined` values.

### `agentRequest`

- An empty response body resolves to `undefined`.
- `res.on("error", reject)`: the agent went away mid-answer (a restart, a self-update). Without it the response never ends and the caller waits forever.
- On timeout the call is rejected first, then `req.destroy()` closes the connection; the error that causes is ignored because the call is already settled.

### `relayBody`

An agent response body as a web `ReadableStream`, for the routes that relay one to the browser (file download, terminal output). The agent is only read as fast as the browser takes the data (the stream pauses the response once `desiredSize` drops to 0 and resumes it on `pull`, `highWaterMark` 1 MiB by byte length): pushing every chunk as it arrived kept whatever the browser had not downloaded yet in the panel's memory, a whole multi-GB file on a slow connection. Cancelling (the browser went away) destroys the agent response and calls `onCancel`. The `try`/`catch` around `enqueue`, `close` and `error` ignore a controller that is already closed (the browser went away).

### `agent`

Per-method notes (methods with no note here have none):

- `health`: `QUICK_MS`. `sysinfo`: `READ_MS`.
- `folderSizes`: how much of `/` each key folder takes. The agent runs `du` (slow on a big disk) and serves the result for 10 minutes; `refresh` measures again. No timeout.
- `apps.update`: one-click update: pull latest from git, reinstall dependencies, build, restart (a task).
- `apps.patchEnv`: upserts keys into the EnvironmentFile (other keys are kept) and restarts the app when it has a routing slot.
- `apps.updateQueue`: "Update all": the queue that checks the apps one at a time and updates each one that has something new.
- `apps.updateAll`: puts apps in the queue (none named = every app the panel manages) and starts it when it is not running.
- `apps.stopUpdateQueue`: takes the apps still waiting out of the queue; the current one finishes.
- `apps.listEnvFiles`: lists every `.env*` file in the app's source folder (the files the app's own framework reads, for example Next.js `.env.local`).
- `apps.saveEnvFile`: creates or overwrites a `.env*` file in the source folder, then optionally restarts the app. `path` is relative to the source folder.
- `apps.deleteEnvFile`: deletes a `.env*` file from the source folder, then optionally restarts.
- `apps.setEntrypoint`: rewrites the app's systemd `ExecStart` and restarts so it takes effect.
- `apps.getEnv`: the EnvironmentFile as KEY/VALUE pairs. It holds secrets: admin pages only, never an MCP tool.
- `apps.dockerInfo`: Docker apps: saved settings, image ids and where the volumes live.
- `apps.imageStatus`: Docker apps: whether the registry has a newer image (a network call, no timeout).
- `apps.setRouting`: moves the app onto another routing slot (a port-mode site), which rewrites `PORT` and restarts, or, with both fields null, takes it off its slot (stop and disable).
- `docker.imageInfo`: what a pulled image, or an app's last build from Git, declares (`EXPOSE` ports, `VOLUME` folders). 404 when there is no such image.
- `system.users`: Linux users from `/etc/passwd` suitable for running cron jobs and the like. Filtered to root plus UID >= 33 (excludes kernel pseudo-users and nobody), sorted with root pinned first. `is_human` is true for root plus UID >= 1000 so the `/users` page can split human accounts from service users; `sudo` is true when the user is a member of the `sudo` group.
- `system.setPanelAccess`: writes the panel access allowlist into nginx; `[]` lifts it.
- `system.setPanelHost`: `create_parent_zone` and `issue_ssl` default to true.
- `system.swap`: the swap file the panel manages (`/swapfile`), other swap, RAM and disk room.
- `system.setSwap`: creates or resizes (`size_mb > 0`) or removes (`0`) `/swapfile` and sets `vm.swappiness`, as a task. Refused (409) when the disk or free RAM cannot take the change.
- `system.hostname`: the server's own hostname (not `PANEL_HOST`) and whether cloud-init would reset it.
- `system.setHostname`: `hostnamectl`, plus the `127.0.1.1` line in `/etc/hosts`, plus a cloud-init drop-in so the name survives reboots. `steps` says what changed.
- `ssl.renew`: re-issues the certificate for `domain` with the full SAN set (www when forced, `mail.<domain>` when it is a mail tenant). Returns the agent task id so the UI can follow it; the certificate lands when the task succeeds.
- `dns.createZone`: `opts.ipv6` publishes the zone's IPv6 records (or not); left out, the agent applies the server default (Settings > DNS & SSL > IPv6).
- `dns.zoneIpv6`: one zone's IPv6: on or off, the records "on" means and whether each is there, and live checks of whether IPv6 will work. Slow (DNS lookups): `ZONE_IPV6_MS`.
- `dns.setZoneIpv6`: publishes (true) or removes (false) the zone's IPv6 records. 409 when switching on while the server has no IPv6 address.
- `ipv6`: the server's IPv6 address that domains with IPv6 on publish, and the default for new domains. `status` uses `IPV6_STATUS_MS`.
- `ipv6.setSettings`: only the fields given are changed. `address` `""` = automatic. A new address moves the records of every zone with IPv6 on; 400 for an address that is not on an interface, 409 when clearing it to none while zones have IPv6 on.
- `mail.createDomain`: `issueSsl` (default true) lets the agent get a certificate covering `mail.<name>` right away. Pass false when the caller is about to issue the site certificate itself, which will carry `mail.<name>` as a SAN.
- `mail.ensureSsl`: makes sure a valid certificate covers `mail.<name>`: re-issues the tenant's site certificate with the mail SAN, or a standalone `mail.<name>` certificate. `task_id` is null when a certificate already covers it.
- `mail.deleteMailbox`: the maildir goes to Files > Trash (restorable for 30 days); `maildir_trash_id` is null when the mailbox had no mail on disk.
- `mail.listAliases`: forwarders, one row per (source, destination). Source `@domain` is the domain's catch-all.
- `mail.trackDelivery`: what Postfix did with mail to or from `address` over the last `days` (1 to 14), newest first. No timeout.
- `mail.ipSettings`: outgoing mail over IPv4 or IPv6: the server default and every domain's choice. No network lookups (`READ_MS`).
- `mail.setIpSettings`: 409 when `ipv6` is chosen while the IPv6 side is not ready, unless `force` is true.
- `mail.ipCheck`, `mail.domainDnsCheck`: the two checks do live DNS lookups and can take several seconds. They get no `timeoutMs`, so they are not cut short.
- `databases.revoke`: drops a user's database-level grants on one database, the inverse of `grant`, wired to the remove mark on the Granted-users chips.
- `databases.importSql`: imports a staged `.sql` dump (uploaded through `/files`, normally into `drive:sql-dumps/`) by piping it through the mariadb CLI as a background task. The agent auto-detects a `CREATE DATABASE` / `USE` header; `target_db` only applies to headerless dumps.
- `databases.deleteUser`: with `host`, drops only `user@host`; without it, every host of the user.
- `postgres`: PostgreSQL, a surface parallel to `databases`. The agent runs `psql` as the `postgres` Unix user (peer auth), so no connection credentials are needed here. The split keeps MariaDB and Postgres independent: each engine has its own routes, types and reserved-name list.
- `postgres.pgvectorStatus`: `available` reflects whether the system package is installed; `enabled` lists the databases that already have `CREATE EXTENSION vector`.
- `notifications.test`: sends a test message to one channel now; rejects when delivery fails. `secret` is a Telegram channel's bot token.
- `notifications.send`: delivers an event the panel raises (My Networks) to the channels subscribed to it. The agent sends it in the background.
- `serverSnapshots`: server snapshots: one encrypted file of the whole server, for moving it to a freshly installed panel. The file itself goes out through `/api/server-snapshots/[name]/download`.
- `serverSnapshots.estimate`: walks everything a snapshot would hold (cached 5 minutes in the agent): no timeout, a large Drive takes a while the first time.
- `serverSnapshots.create`: the passphrase only travels in this body: never stored, logged or audited.
- `serverSnapshots.pull`: fetches a snapshot from another server's one-time link into `incoming/`. `url` is the link without its fragment; the secret (the fragment) travels separately and never on a command line.
- `serverSnapshots.importPreflight`: opens the snapshot (the passphrase is checked here: scrypt takes a second or two) and says whether this panel can take it. `READ_MS`, as do `import` and `discardImport`.
- `firewall.deny`: the agent answers 409 for a port sshd listens on, or 80 or 443, unless `force` is set. `force` is only sent once the operator confirmed past that.
- `firewall.unbanAll`: bulk-unbans every IP in a jail, then restarts fail2ban so any in-memory failure counters reset too. Useful as an "I've fixed the misconfigured client, let everyone retry" panic button.
- `firewall.failedByIp`: per-IP failure breakdown for a jail (the agent parses `/var/log/fail2ban.log`).
- `firewall.syncOperatorIgnoreip`: mirrors `panel.ip_allowlist` from `panel.db` into fail2ban's dovecot `ignoreip`. The agent reads the setting itself, so no body is needed.
- `ssh.remove`: `purgeKeypair` (a panel-generated keypair name) additionally deletes `~/.ssh/<name>` and `<name>.pub` and strips the matching `Host` block from `~/.ssh/config`, freeing the name for a future `generateKeypair`.
- `ssh.setConfig`: the agent answers 409 when the change would leave no way to log in (password login off while nobody has a key), unless `force` is set.
- `files`: the visual filesystem browser behind `/files`. Every call is scoped to a named root (see the agent's `files::ROOTS`), which is also the jail: the agent canonicalises and refuses anything resolving outside it. Deletes go to a 30-day trash, never straight to `rm`.
- `files.list`: lists one directory. `path` is relative to the root; `""` is the root.
- `files.move`: moves items into `dest` (a directory relative to the same root). Partial success is normal: read `errors` for the ones that did not move.
- `nginxCustom.get` / `nginxCustom.put`: read or replace the custom nginx directives of a site or app domain (`/sites/<domain>/nginx-custom`). The agent keeps them in `/etc/nginx/vps-redirects/<domain>/custom.conf`, runs `nginx -t` (rolling back on failure) and reloads; empty text removes them.
- `redirects.put`: replaces the FULL redirect rule set for one domain. The agent rewrites `/etc/nginx/vps-redirects/<domain>/redirects.conf`, makes sure the vhost includes it, runs `nginx -t` (rolling back on failure) and reloads. An empty list removes the file. 409 when the domain has no panel-managed site or app vhost.
- `tasks.list`, `tasks.get`: `QUICK_MS`.
- `quickInstall.list`: lists the quick-install recipes. Pass `{ checkUpdates: true }` to also probe the registry for image updates (sets `update_available` on the n8n card). Off by default: only the `/apps` strip, which renders n8n, asks for it, so `/databases` does not pay the registry round trip.
- `quickInstall.getRoundcubeSettings`: reads the Roundcube container's current IMAP/SMTP target so the panel UI can show it as editable and warn when it drifts from the host's postfix `myhostname`.
- `quickInstall.updateRoundcubeSettings`: recreates the Roundcube container with the supplied values and wipes the cached config volume. Returns a task id so the UI can stream the docker recreation log.
- `quickInstall.getN8nSettings`: reads the n8n container's current public-URL env vars plus any routing-slot suggestions from `/domains` (port-mode sites mapped to `upstream_port=5678`).
- `quickInstall.updateN8nSettings`: recreates the n8n container with `N8N_HOST`, `N8N_PROTOCOL`, `WEBHOOK_URL` and `N8N_EDITOR_BASE_URL` set from the operator's input. Preserves the current bind and the `n8n_data` volume (workflows, credentials, sqlite DB), which are untouched.
- `quickInstall.updateN8n`: pulls the latest `n8nio/n8n` image and recreates the container on it. Preserves the operator's public-URL env, the port bind and the `n8n_data` volume (workflows, credentials, sqlite DB). Returns a task id so the UI can stream the update log.
- `quickInstall.getPhpMyAdminSettings`: reads the phpMyAdmin container's current `PMA_ABSOLUTE_URI` plus any routing-slot suggestions from `/domains` (port-mode sites mapped to `upstream_port=8081`).
- `quickInstall.updatePhpMyAdminSettings`: recreates the phpMyAdmin container with `PMA_ABSOLUTE_URI` set from the operator's input. An empty string clears the env var. Preserves the current bind. Fixes the "Failed to set session cookie" login error when phpMyAdmin is behind an nginx HTTPS proxy.
- `tailscale`: Tailscale on this server (installed by the quick-install recipe).
- `tailscale.status`: state, this server's tailnet address, machines, settings and, while a login started here waits, the login link. The link lets whoever opens it put this server in their tailnet: admins only.
- `tailscale.login`: `tailscale up --reset` with the options, as task `tailscale:up`: waits up to 15 min for someone to open the link, or logs in with the key.
- `tailscale.saveSettings`: `tailscale set` for a logged-in server; other settings stay.
- `privacy`: Settings > Privacy. An agent older than this answers these routes with a bare 404.
- `privacy.status`: what the web server logs and how long logs are kept, as it holds now (`READ_MS`).
- `privacy.apply`: reads the privacy settings from `panel.db` and brings the system to them. A part that could not be applied comes back `ok: false`. No `timeoutMs`: it changes the system and is not cut short.
- `privacy.subjectSearch`: what the server holds about one email address or IP address. The value always travels in the body: a URL would end up in logs. `SUBJECT_SEARCH_MS`.
- `privacy.subjectErase`: replaces the subject in the listed sources, the erasable ones only. No `timeoutMs`: rewriting log files takes as long as it takes.

### Privacy types

- `PrivacyPart`: `id` is `"nginx_logs"`, `"journal"` or `"nginx_log_files"`; `wanted` is plain words for what the settings ask for; `actual` is plain words for what the system does now; `detail`, when not ok, says why and what to do (may be empty).
- `PrivacyStatus`: `log_ip`, `log_query` and `retention_days` are the settings as stored in `panel.db`; `notes` are plain sentences, shown as they are.
- `SubjectSource`: one place that holds records about the person asked about. `id` is stable, for example `"nginx_access"`, `"journal_mail"`, `"mailboxes"`; `count` is the matching records (lines, rows); `samples` holds up to 20 matching records, newest first; `truncated` means more matches exist than were counted or sampled; `erasable` means an erase can act on this source; `note` says what this is and, when not erasable, what happens to it instead.

### Tailscale and quick-install types

- `TailscaleOptions`: what the panel sets on Tailscale. An empty `hostname` = the server's own.
- `TailscaleNode`: `dns_name` is the MagicDNS name, no trailing dot; `last_seen` is RFC 3339, only for a machine that is offline; `exit_node` means this server sends its internet traffic through that machine.
- `TailscaleStatus`: `daemon` is `systemctl is-active tailscaled`; `backend_state` is Running, NeedsLogin, NeedsMachineAuth, Stopped, Starting or NoState.
- `PhpMyAdminSettings`: `absolute_uri` is the current `PMA_ABSOLUTE_URI` env value on the container (empty if unset); `bind` is the current bind (`"127.0.0.1"` or `"0.0.0.0"`); `suggested_domains` are the domains in `panel.db` with a port-mode site at `upstream_port=8081`.

### Files types

- `FileRoot`: a browsable jail on the `/files` page. `writable` false = browse only (logs, nginx config). `exists` false = the directory is not on this box.
- `FileEntry`: `modified` is RFC 3339 UTC, or null when the mtime could not be read; `mode` is four octal digits, for example `"0755"`; `link_target` is the verbatim symlink target (not resolved); `locked` is true when the entry cannot be renamed, moved or deleted: a protected system path, an ancestor of one, or a top-level directory.
- `FileListing`: `path` is relative to the root, forward-slashed, `""` at the root itself; `writable` is true when new items may be created in THIS directory; `truncated` is true when the directory holds more items than the agent returns.
- `FileBatchResult`: move and trash are batch operations: `errors` carries the per-item failures so a drop of five items that half-lands still reports both halves.
- `TrashRow`: `original_path` is the absolute path the item came from (restore puts it back there); `days_left` is whole days until the agent's purge loop collects it (30-day retention).

### SSH, users and quick-install types

- `SshServerConfig`: what sshd actually runs with (`sshd -T`, drop-ins included). `idle_timeout_minutes` is `ChannelTimeout` for sessions, in minutes; 0 = never.
- `SystemUserRow`: `is_human` is true for root plus UID >= 1000, that is operator-shaped accounts, and false for service users (www-data, redis, postgres, ...); `sudo` is membership in the Debian/Ubuntu `sudo` group; `reserved` marks a reserved system account: the agent refuses password reset and delete.
- `QuickInstallRecipe.update_available`: for installed docker recipes whose image is tracked (currently n8n): true when the registry has a newer image than the running container. null = not applicable or the registry could not be reached.

### Server snapshot types

- `ServerSnapshot`: `name` is the stem `<host>-<YYYYMMDD-HHMMSS>Z`; `origin` is `"local"` (made here) or `"pulled"`; `location` is the folder it is in (`"local"`, made here, or `"incoming"`, pulled from another server); `import_unfinished` means an import of it stopped part way and can be continued or discarded.

### Disk, swap and hostname types

- `FolderKind`: `data` = kept by people or apps, `system` = OS, panel and its tools, `cache` = downloaded again when needed, `leftover` = left by builds or updates.
- `FolderSize`: `parent` is the listed folder this one sits in (its bytes are part of that one's); `bytes` is null when `du` failed or timed out.
- `FolderSizes.used_bytes`: `df` Used; total - used - avail is the filesystem's reserve for root.
- `SwapArea.kind`: `"file"` or `"partition"`, as `/proc/swaps` says.
- `SwapStatus` (`GET /system/swap`): `unsupported` says why this server cannot have a swap file (a container), null when it can; `file_bytes` is the size on disk, null when there is no swap file; `size_bytes` is as the kernel uses it (a little under `file_bytes`), 0 when not active; `in_fstab` means `/etc/fstab` turns it on at boot; `other` is every other active swap area; `leftover_bridge` is a temporary file an interrupted change left (the next save removes it); `disk_reserve_bytes` is always kept free: the larger of 2 GiB and 10% of the disk; `max_mb` is the largest swap file the disk takes now, the current file's space included; `busy` means a swap change is running.
- `HostnameStatus` (`GET /system/hostname`): the server's own name, separate from `PANEL_HOST`. `hostname` is the static hostname (`/etc/hostname`): the name after a reboot; `running` is the running kernel's hostname; `cloud_init` means cloud-init is installed, so it resets the hostname at boot unless told not to; `preserved` means the panel's cloud-init drop-in is in place.

### App and Docker types

- `AppRow.source_dir_state`: `"missing"` = `/srv/apps/<name>` does not exist; `"empty"` = exists but contains nothing; `"populated"` = exists with code; `"none"` = a Docker app, which has no source folder. `image`: Docker apps from a registry: the image they run, as entered. `docker_build`: a Docker app built from the Dockerfile in its Git checkout.
- `DockerBuildSpec`: builds a Docker app's image from its Git checkout (`/srv/apps/<name>`). `context` is the folder of the repo sent to the build, relative to its root (`"."`); `dockerfile` is relative to the context, as in Docker Compose; `args` are `--build-arg` values (they end up in the image history: no secrets).
- `DockerSpec`: a Docker app's settings (`/etc/vps-panel/apps/<name>.docker.json`). `image` is `""` when built from Git; `container_port` is the port the app listens on inside the container; `volumes` are folders inside the container kept in named volumes; `memory_mb` and `cpus`: 0 = no limit; `build`, when set, means built from Git instead of pulled.
- `DockerAppInfo`: `previous_id` is the image Update rolls back to; `current_commit` and `previous_commit`, when built from Git, are the commits of those two images.
- `DockerImageStatus.update_available`: null = could not tell (see `error`).
- `DockerImageInfo.user`: `""` = root.
- `DockerStatus.running`: the daemon answers.
- `AppUpdateOutcome`: one app in an Update all run. `task_id` is the app's own update task, when one ran.
- `AppUpdateQueue`: the Update all queue (agent `app_update_queue.rs`). `task_id` is the running queue's task, else the last run's; `done` is what the current (or last) run did so far, in order.
- `AppEnvFile`: `path` is relative to the source folder, forward-slashed (for example `.env.local`); `abs_path` is the absolute on-disk path, for display; `content` is the file body, empty when `too_large`; `too_large` is set when the file exceeds the inline cap, and the file is then shown read-only.
- `AppEnvFilesResp.truncated`: true when the scan hit the result cap and stopped early.
- `CreateApp`: `exec_start`: omit to keep the existing unit's `ExecStart` on a re-deploy (`/usr/bin/npm start` for a new app). `env`: omit to keep the existing EnvironmentFile on a re-deploy (empty for a new app); a list replaces the file. `repo_url`: an optional git repo to clone into `source_dir` before the deploy runs; streamed git and npm output goes into the task log. `step`: which subset of the pipeline to run; default = full deploy. Docker apps: `pull` / `deploy` / `all` from a registry, `pull` / `build` / `deploy` / `all` from Git. `docker`: for runtime `"docker"`, the image settings (omit on a re-deploy to keep the saved ones).
- `AppRoutingResp`: `bound` (assign only) means the app came up on the new port within the wait window; `log` is the `journalctl` tail when `bound` is false.

### Certificate and DNS types

- `CertRow.serving`: false = no nginx vhost serves this name any more (site removed, certificate kept). The renewal loop skips these and the dashboard does not count them as expiring.
- `ZoneRow.ipv6`: IPv6 is on for the zone. Missing from an agent older than the switch.
- `UpdateRecord`: `name` is the new record name: `"@"` or empty = apex, a bare label = `<label>.<zone>`; `type` is the new record type (for example switching A to CNAME), validated server-side.

### Mail and IPv6 types

- `MailDomainRow.ip_preference`: which protocol this domain's outgoing mail uses. Missing from an agent older than the IPv4 / IPv6 setting.
- `MailIpProtocol`: outgoing mail: the IP protocol Postfix tries first; the other is the fallback.
- `MailIpPreference`: per mail domain: follow the server-wide default, or a protocol of its own.
- `MailIpDomain`: `preference` is what is stored for the domain; `effective` is what that resolves to right now.
- `MailIpSettings`: `server_ipv4` is the public IPv4 mail leaves from and A / SPF publish; `server_ipv6` is the public IPv6 mail leaves from and AAAA / SPF publish, null = none usable; `domains` is every mail domain, sorted by name; `notes` are plain sentences, shown as they are under the setting; `ipv6_active`: Postfix sends over IPv6 right now. False while the IPv6 side has not passed its check: mail then goes out over IPv4 only, whatever is chosen. Missing from an agent that does not report it.
- `MailCheckItem`: `id` is stable, for example `"ptr"`, `"spf"`, `"aaaa"`; `detail` is what was found and, when not ok, what to do about it.
- `MailIpFamilyCheck.ready`: the address is set and no check failed.
- `MailIpCheck.helo_host`: the name Postfix introduces itself with (`myhostname`).
- `MailDomainDnsCheck.managed`: the zone is in this panel's PowerDNS, so Reconcile zone can repair it.
- `Ipv6Candidate`: a global IPv6 address on one of the server's network interfaces. `note`, for example "the panel hostname's AAAA record points here"; may be empty.
- `Ipv6Source`: where the address in effect comes from: the stored choice (`setting`), the panel hostname's AAAA record (`hostname`), the only address on the interfaces (`interface`), or nowhere (`none`).
- `Ipv6Status`: `address` is the server's IPv6 address in effect, null = none; `setting` is `ipv6.address` as stored, `""` = automatic; `candidates` leaves out temporary and deprecated addresses; `domains_on` is the zones with IPv6 on; `notes` are plain sentences, shown as they are.
- `DomainIpv6Record.present`: the record is in the zone now.
- `DomainIpv6`: `address` is the server's IPv6 address in effect; `can_enable` is false only when the server has no IPv6 address at all; `records` is what "on" means for this zone; `checks`: will IPv6 work for this domain. `warn` and `fail` never block switching on. Same shape as the mail checks.
- `MailDomainCreateResp.ssl_task_id`: the agent task issuing a certificate that covers `mail.<name>`, or null when one already does or the caller asked for `issue_ssl=false`.
- `MailSslResp.task_id`: null when a valid certificate already covers `mail.<name>` (nothing to do).
- `MailTrackRow`: `time` is `journalctl` short-iso, for example `2026-10-11T14:11:03+0200`; `from` is `""` for bounce notices and Out of Office replies (null sender); `to` is `""` while nothing has been tried yet (status queued); `orig_to` is the address the mail was sent to, when a forwarder rewrote it.

### Database types

- `DbGrantedUser`: a `user@host` pair holding database-level grants on a database. Global `ON *.*` grants and wildcard-pattern grants do not appear here (they live outside `mysql.db`'s per-schema rows, or would attach to every row as noise).
- `DbImportAccepted`: an accepted SQL-dump import. `database` is what the import targets: detected from the dump's own header, or the caller's pick for headerless dumps. Progress streams through `/api/tasks/[task_id]/stream`.
- `PgRole`: a Postgres login role. There is no host concept like MariaDB: Postgres handles host-based auth in `pg_hba.conf`, and the role itself is not host-scoped.
- `PgDatabase`: `owner` is the role name, resolved server-side via a `pg_authid` join, so the UI can show "owned by main" without a follow-up lookup.

### SSH key and site types

- `KeyRow.keypair_name`: set when the row was generated by the panel and a private key file still exists on disk under `~/.ssh/<keypair_name>`. It drives whether the UI offers a "View private key" action. `authorized`: false for a keypair in `~/.ssh/` whose public half is not in `authorized_keys` (for example a deploy key put there by hand): the server can use it to reach other hosts, but it does not log in here. Such keys are listed after the `authorized_keys` lines. `opens_shell`: the line is a key that can open a shell.
- `SiteStatus.covered_by`: set when the name has no certificate of its own but the parent domain's certificate lists it as a SAN (`mail.<d>` or `www.<d>` riding on `<d>`).
- `SiteListEntry.kind`: `"site"` = panel-managed, `"app"` = a panel-deployed app, `"panel-host"` = the panel UI vhost, `"external"` = a manual deploy. The UI shows the "Remove from agent" action only for `"site"` and `"external"`.

## `src/lib/appPort.ts`

### `changeAppPort`

Changes the port of a domain that is bound to an app, keeping the `apps` row, the `sites` row, the unit and the vhost on the same port. Used by the domain page (`updateSiteRouteAction`) and MCP `sites.update`. Returns `null` when no app is bound or the app is already on that port (the caller then only updates the site).

- Refused before anything is touched: ports below 1024, a quick-install service's port, a port recorded for another app (that app may be stopped, so the agent's in-use check would not see it).
- Order: the vhost first, so nginx has accepted the new route before the app is stopped and the domain is down only while the app restarts. This step leaves SSL and Force www as they are (`issue_ssl: false` keeps the HTTPS the site has): a certificate task started here would block pointing the vhost back.
- Then `agent.apps.setRouting` with `port_change`. `kept` (the app did not come up and is back on its old port) or an agent error points the vhost back and throws `PortChangeError`, whose `log` is the journal of the failed start.
- `panel.db` is written only after both moved. Other port-mode sites that still point to the old port are named in `warning`; they are not bound to the app, so they are not changed.
- Audited as `apps.port.set`.

## `src/lib/appRouting.ts`

### `applyAppRouting`

Binds a panel app to a routing slot, or takes it off its slot (`domain` null). It is shared by the `/apps/<name>` form and the MCP tool (`apps.set_domain`) so `panel.db` is written the same way on both paths: only after the agent has actually moved the unit (`agent.apps.setRouting`). It throws with an operator-readable message; callers decide how to surface it.

- No `apps` row: throws `no panel record for "<name>" - re-run Deploy to register it`.
- The domain is trimmed and lowercased and must be one of `freeSlotsFor(name, ...)`; otherwise the error names why the slot is taken (`slotUnavailableReason`) or says it is not a port-mode site and must be created on `/domains` first.
- An agent failure writes an `apps.domain.set` audit row with `result: "error"` and rethrows; on success the `apps` row gets the new `subdomain` and `port` (`""` and `0` when unassigned) and an `ok` audit row, whose message notes "assigned, but the app did not bind the port (stopped)" when the agent reports `state === "assigned"` and not `bound`.
- For an unassign, the returned `domain` and `port` are the ones that just went dark (the app's previous values).

## `src/lib/agentEnv.ts`

The panel-side copy of the rules for MCP env appends (`apps.add_env`), so a bad call fails before it reaches the agent. `AGENT_ENV_KEY_RE` is `^BY_AGENT_[A-Z0-9_]+$`, names are at most `AGENT_ENV_KEY_MAX` (128) characters, values at most `AGENT_ENV_VALUE_MAX` (8192) UTF-8 bytes and free of `\r`, `\n` and `\0`. `checkReplaceEnvKey` (for `apps.replace_env`) takes any env name (`[A-Za-z_][A-Za-z0-9_]*`) except the protected ones: `PROTECTED_NAMES` and anything starting `LD_` or `DYLD_`, compared upper-cased. Must stay in step with `agent/src/handlers/agent_env.rs`, which enforces the same limits.

## `src/lib/appRows.ts`

`panel.db` bookkeeping for app deploys, shared by the `/apps` deploy form and the MCP `apps.create` tool. MCP deploys used to write no row at all, so their slot looked free to the pickers and `apps.set_domain` refused them.

### `recordedApp`

What `panel.db` recorded for an app (`runtime`, `source_dir`), or null.

### `slotConflict`

Why `port` or `subdomain` cannot go to `name`: another app already has it (port 0 and an empty subdomain never conflict). Returns `port <p> is already used by app <x>` or `<subdomain> is already used by app <x>`, or null.

### `unprovenApps`

Apps that have never come up: name to the task ids of their deploys so far, oldest first. Only the newest of them may take the row away again. It lives on `globalThis` (`__appsUnproven`) because the deploy form and the MCP route can be separate module instances.

### `recordAppDeploy`

Records a deploy the agent accepted (an upsert of the `apps` row; `entrypoint` defaults to `/usr/bin/npm start` on insert and keeps the old value when `exec_start` is absent; `repo_url` keeps the old value when absent). A brand-new app whose deploy then fails is removed again, so `/apps` never lists an app that never ran. When a redeploy fails, the row goes back to what it was, as the agent puts the previous version back; when the task's last line has the agent's `NEW_SETTINGS_KEPT` sentence, the agent kept the new settings, so only the subdomain and its HTTPS go back. Watching the task happens in the background; if the panel restarts meanwhile the row simply stays, as before.

- A row whose first deploy is not settled yet (it is still in `unprovenApps`) still counts as a brand-new app: the new task id is appended and `forgetIfDeployFails` watches it.
- An existing, proven app whose port, subdomain, source folder, runtime, start command or repository URL changed is watched by `restoreIfDeployFails`.

### `RecordedSlot`

The `source_dir`, `port`, `subdomain`, `runtime`, `ssl_enabled`, `entrypoint` and `repo_url` read before the upsert.

### `restoreIfDeployFails`

An app that has run, redeployed onto another slot or folder: if that deploy fails, the row goes back to what it was. The new values were written when the agent took the deploy, but a failed deploy never published the new slot's vhost, so the old slot is still the one nginx sends to the app; a row left on the new one made Update and the slot pickers work on a slot the app does not have. Only what this deploy wrote is put back (the `UPDATE` matches the row only while it still holds this deploy's values): a later deploy or domain change keeps its values.

### `taskOutcome`

How the task ended, or null when it was still running after an hour (`60 * 60 * 1000` ms). It polls `agent.tasks.get` every 3000 ms; a failed lookup is just retried.

### `forgetIfDeployFails`

Removes the row of a brand-new app when the deploy `taskId` fails, unless the row is no longer this deploy's. A second deploy started before the failure was noticed here (the task is looked at every 3 s) reuses the row, and the first deploy's failure used to delete it under the second one.

- Outcome not `failed` (the app came up, or nobody can tell): the row stays from then on and the name leaves `unprovenApps`.
- If this task is not the newest in the list, a later deploy has the row now; what happens to it is that one's call.
- The agent runs one deploy of an app at a time, so the earlier ones are over. If one of them did not fail (it came up), the app has run and keeps its row.
- Checked again after those lookups (`isNewest`): a deploy accepted during them has the row. Only then is the row deleted.

## `src/lib/appSlots.ts`

### `RoutingSlot`

A port-mode site from `/domains`: `site-<domain>` proxies to `127.0.0.1:port`. `boundTo` is the panel app already on this slot (or sharing its port), if any; `service` is the quick-install service whose default port this slot proxies to, if any (`SERVICE_BY_PORT`, built from `QUICK_INSTALL_RECIPES` with `default_port > 0`).

### `listRoutingSlots`

Every routing slot (sites with `mode = 'port'` and an upstream port, by domain) with who already owns it. Bound and service slots must never be offered to another app: the agent still checks the port at assignment time, but the dropdowns on `/apps/new` and `/apps/<name>` are what keep an operator from picking a taken one in the first place. A second site pointing at an app's port would serve that app too, so it counts as taken by the same app (`appByPort`).

### `freeSlotsFor`

The slots `appName` may pick: unowned ones (no service, not bound) plus the one it already holds.

### `slotUnavailableReason`

Why a slot is hidden from `appName`'s picker, for the hint line: `service <name>` or `app <name>`, or null.

## `src/lib/audit.ts`

The audit log: writing rows to `audit_log`, listing them, and the panel time zone helpers that the audit page (and other pages) use to group and format timestamps.

### `writeAudit`

Inserts one `audit_log` row. The request itself is never stored: `request_hash` is the first 32 hex characters of the SHA-256 of `JSON.stringify(request)`, or null when no request is given.

### `AuditRow`

`actor_email` is joined from `users(email)`. It is null when `actor_id` is null (a system action) or when the user row was since deleted.

### `AUDIT_SELECT`

A centralised SELECT so `listAudit` and `listAuditForDay` stay in lockstep. The `LEFT JOIN users` keeps rows whose `actor_id` no longer exists (or is null for system actions) but pulls in the email when available.

### `listAudit`

The newest rows by id, default limit 200.

### Time zone handling

`audit_log.ts` is stored in UTC via SQLite's `datetime('now')`. The UI renders in the panel time zone (the original note named Europe/Berlin, CEST in summer and CET in winter, with DST boundaries handled by `Intl`; the zone is now the configurable one below). Day grouping has to happen in the operator's time zone: a 22:30 UTC event in summer is already 00:30 the next day in Berlin, and grouping by UTC date would put it in the wrong bucket.

### `getPanelTimezone`

The display and grouping time zone is operator-configurable via Settings > Panel timezone (setting `panel.timezone`). Default `UTC`, so a fresh install with no setting still renders cleanly. It is read at call time (not at module load) so a settings save takes effect on the next request without restarting the panel. A value `Intl` rejects (the setting got corrupted somehow) falls back to `UTC` and rendering continues.

### `parseUtcTimestamp`, `toTzDay`, `todayInTz`

`parseUtcTimestamp` turns a `"YYYY-MM-DD HH:MM:SS"` UTC string into a `Date`. `toTzDay` turns a `Date` into `"YYYY-MM-DD"` in the configured zone (`en-CA` format). `todayInTz` is today in the configured zone as `"YYYY-MM-DD"`.

### `tzOffsetMinutes`

Resolves the configured zone's UTC offset (in minutes) for a given instant, from the `shortOffset` time zone name. Formats observed: `"GMT+2"`, `"GMT+02:00"`, `"GMT-5"`, `"GMT"` (for UTC). `GMT`, `UTC` and an unparseable label count as 0.

### `toSqlUtc`

Formats a `Date` as `"YYYY-MM-DD HH:MM:SS"` in UTC for SQLite comparison.

### `tzDayToUtcRange`

Computes the UTC range `[start, end)` that corresponds to a single calendar day in the configured zone. Used to query audit rows for "today in the operator's zone" rather than "today in UTC", which can differ by 24 h around local midnight. The end is the start of the next day (`tzMidnightUtcMs` of the next date).

### `tzMidnightUtcMs`

The UTC instant at which calendar day `day` starts in `tz`. The offset is the one in force at that midnight, and the day ends where the next one starts: with the offset at noon and a fixed 24 hours, the day the clocks change started an hour off and showed an hour of its neighbour's entries. It computes first with the offset at UTC midnight, then with the offset at the instant that gives, which is the local midnight unless the change happens within those few hours.

### `listAuditDays`

The distinct calendar days in the configured zone that have at least one audit entry, newest first. Powers the audit page's "prev/next day with entries" pager.

- For every UTC date with entries it takes its first and last entry and re-groups them in JS by local date, so a single UTC date that straddles two local dates produces both buckets correctly.
- The UTC dates are walked on the index on `ts` (`idx_audit_log_ts`), newest first: the last entry of a date, the first one of that date, then the last entry before it. Each step is one index lookup. Grouping by `substr(ts, 1, 10)` read the whole table once for the list of dates and once more for every date in it, on each visit to `/audit`.
- The bare `"YYYY-MM-DD"` is used as the comparison bound: it sorts before every timestamp of that date and after every one of the dates before it.

### `listAuditForDay`

Rows of one day in the configured zone (through `tzDayToUtcRange`), newest first, default limit 2000.

### `formatAuditTs`

`"YYYY-MM-DD HH:MM:SS"` UTC to `"DD/MM/YYYY HH:MM:SS"` (24-hour) in the configured zone.

### `formatLongDay`

`"YYYY-MM-DD"` as a long date with its weekday, for the day titles of `/audit` and `/tasks`. Rendered at noon UTC of that day so the weekday is unambiguous around DST; text that is not a day comes back as it is.

## `src/lib/auth.ts`

Sessions: JWT access and refresh tokens (HS256 with `config.jwtSecret`), their `sessions` rows, the auth cookies, and the session and admin guards.

### `Session`

- `remember`: true when the operator ticked "Remember me" at login. It is carried through the access and refresh JWTs so the TOTP re-issuance and future refresh cycles keep using the 30-day TTL instead of the configured default.
- `refreshJti`: the jti of the refresh token issued with this access token (claim `rjti`), so logout can revoke it too. Absent on tokens issued before this claim existed.

### TTL constants

`SESSION_TTL_KEY = "panel.session_ttl_minutes"`, `MIN_TTL_SECONDS = 60`, `MAX_TTL_SECONDS = 30 * 24 * 60 * 60`.

`REMEMBER_TTL_SECONDS`: the TTL applied to both access and refresh tokens when the operator ticked "Remember me" at login. Same as `MAX_TTL_SECONDS` (30 days), chosen so the cookie survives the configured `panel.session_ttl_minutes` default but does not outlive the session DB-row cleanup horizon. Exported so the `/api/auth/refresh` route can mirror the same TTL when refreshing a remembered session.

### `resolveSessionTtl`

The configured session TTL (`panel.session_ttl_minutes`, default `ACCESS_TTL_SECONDS / 60`), clamped to 60 s .. 30 days; the same value for access and refresh.

### `issueSession`

- Remember me overrides the configured `panel.session_ttl_minutes` default for this session only. The setting still applies to non-remembered logins.
- The access token carries `sub`, `email`, `role`, `needsTotp`, `remember`, `rjti` and `typ: "access"`; the refresh token `sub`, `typ: "refresh"`, `needsTotp`, `remember`.
- A new sign-in starts a token family (a random `family` stored on both `sessions` rows): refreshes carry it on, and signing out revokes all of it (`revokeSessionFamily`).

### `setAuthCookies`

The access cookie (`COOKIE_NAME`, path `/`) and the refresh cookie (`REFRESH_COOKIE`, path `/api/auth/refresh`), both `httpOnly`, `sameSite: "strict"`, `secure` per `config.cookieSecure`.

### `clearAuthCookies`

A cookie is only replaced by one with the same path. Deleting the refresh cookie at the default `/` left it in the browser after logout, so it is deleted with path `/api/auth/refresh`.

### `getSession`

Valid only for a verified `typ: "access"` token whose `sessions` row exists and is not revoked.

### `requireSession`

Redirects to `/login` without a session and to `/totp` while `needsTotp`.

### `requireAdmin`

Like `requireSession()`, but additionally requires the `admin` role. EVERY state-changing or privileged server action must call this instead of `requireSession()`: server actions are POST-invokable endpoints, so the form UI is no gate. Without a role check here a non-admin (`"user"` role) session could reach root-capable operations (deploy code, reset the root password, plant SSH keys, open the firewall, schedule root cron, self-update, restore backups). It throws for non-admins (`forbidden: admin role required`, matching the `users.ts` pattern); the thrown error surfaces as a rejected server action for the rare unauthorized caller. Pure read-only or list actions may stay on `requireSession()`.

### `revokeSessionFamily`

Revokes every token of the sign-in that `jti` belongs to: the access tokens earlier refreshes replaced would otherwise stay valid until they expire (up to 30 days with Remember me), so signing out has to reach them too. Then revokes `jti` itself.

### `syncAdminFromEnv`

Seeds the admin from `config.bootstrapEmail` / `config.bootstrapPassword` (email trimmed and lowercased, password hashed with `crypto.hashPassword`), but only when there is NO admin yet. `.env` is a one-time bootstrap value from install time; once an admin exists in the database the user's chosen email and password are authoritative. Without this guard, changing the admin email from the UI got overwritten on the next login (no user with the OLD `.env` email was found and a fresh one was created), and the old behaviour also silently reset the password back to `ADMIN_INITIAL_PASSWORD` every time the user logged in after changing it.

## `src/lib/clipboard.ts`

### `copyText`

Copies text to the clipboard from a click handler; resolves to whether it worked. `navigator.clipboard` exists only in a secure context (HTTPS, or localhost), and a fresh install serves the panel over plain HTTP until the panel host has a certificate. There the older `execCommand("copy")` on a hidden (fixed, `opacity: 0`, read-only) textarea still works. When `navigator.clipboard.writeText` is refused (permissions, document not focused) it also tries the fallback. Focus returns to the previously focused element afterwards (`preventScroll`).

## `src/lib/config.ts`

Server-only environment config, read lazily through getters (so a missing variable throws only when it is used).

### `config`

- `jwtSecret` (`JWT_SECRET`) and `agentToken` (`AGENT_TOKEN`) are required: `env <NAME> is not set` otherwise.
- `agentSocket` defaults to `/run/vps-panel/agent.sock`; `panelDbPath` to `/var/lib/vps-panel/panel.db`.
- `panelHost` (`PANEL_HOST`) can be empty in "IP-only" mode (the operator has not picked a real FQDN yet). It does not throw: callers decide whether they need a hostname.
- `cookieSecure` is true unless `COOKIE_SECURE` is `"0"`.
- `bootstrapEmail` (`ADMIN_EMAIL`) and `bootstrapPassword` (`ADMIN_INITIAL_PASSWORD`) are null when unset (see `auth.ts` `syncAdminFromEnv`).
- `mcpToken` (`MCP_TOKEN`): the bearer token external MCP clients (Claude Desktop, Cursor, ChatGPT custom GPTs, ...) present at `/api/mcp`. Null when unset or empty: the MCP endpoint then returns 503 and the `/ai-agent` preview UI shows a disabled status pill. It is set in `/etc/vps-panel/.env`, followed by a panel restart.

### Cookie and TTL constants

`COOKIE_NAME = "vps_panel_session"`, `REFRESH_COOKIE = "vps_panel_refresh"`, `ACCESS_TTL_SECONDS = 60 * 60` (1 hour), `REFRESH_TTL_SECONDS = 60 * 60 * 24 * 7` (7 days).

## `src/lib/crypto.ts`

Password hashing with argon2 (`@node-rs/argon2`), `PARAMS`: `memoryCost: 64 * 1024`, `timeCost: 3`, `parallelism: 4`.

### `dummyPasswordHash`

A real argon2id hash of a random secret (computed once and cached), for spending the same time on a login attempt for an unknown email as for a wrong password.

### `verifyPassword`

A malformed hash counts as a mismatch (false), never a throw.

## `src/lib/csp.ts`

The panel's Content-Security-Policy. One list for both places that send it, so they cannot drift apart:

- `src/proxy.ts`, for every page: a fresh nonce per request. Next reads it from the request's copy of the header and puts it on the scripts it emits; an injected `<script>` has no nonce and does not run.
- `next.config.ts`, without a nonce, for what the proxy does not handle (static files, the tab icon, the upload route) and for API answers: no inline script is allowed there at all.

It is a plain module (no `server-only`): `next.config.ts` loads it outside the app.

### `contentSecurityPolicy`

- `script-src 'self'`, plus with a nonce `'nonce-<n>'` and `'strict-dynamic'`: the chunks Next's own (nonced) scripts load later are trusted through them. Browsers that know `'strict-dynamic'` ignore `'self'` then.
- `'unsafe-eval'` only outside production: React's dev build uses eval for its error overlays; production never does.
- `style-src 'self' 'unsafe-inline'`: inline styles are everywhere in the app (style attributes, the theme on `<html>`), so styles stay as they were.
- The rest: `default-src 'self'`, `img-src 'self' data: blob:`, `font-src 'self'`, `connect-src 'self'`, `frame-ancestors 'none'`, `base-uri 'self'`, `form-action 'self'`.

### `newNonce`

A nonce for one response: 128 random bits (16 bytes), base64.

## `src/lib/csrf.ts`

### `originRefusal`

Cross-site request forgery guard for mutating requests, shared by `src/proxy.ts` and the route the proxy skips (`/api/files/upload`). No `"server-only"` import: the proxy bundle loads this too.

The `Origin` must be the host the browser addressed (nginx passes it through as `Host`, also `X-Forwarded-Host`), or the configured panel host (`PANEL_HOST`, also with `:10000`), or `localhost:10000` / `127.0.0.1:10000`. Comparing only with `PANEL_HOST` refused every login on a box reached by another name or address than the one in `.env` (a NAT'd VPS whose `PANEL_HOST` is the private IP).

Returns why the request is refused (`400 "invalid origin"` for an unparseable Origin, `403 "origin mismatch"`), or null when it may go on. A request without an `Origin` header is not refused here.

## `src/lib/db.ts`

`transfers` table: one row per server transfer and direction ([panel-transfer.md](panel-transfer.md)).

The panel's own SQLite database (`better-sqlite3`, `config.panelDbPath`), its schema and its in-place migrations.

### `db`

Opens the database once per process (the parent folder is created if missing), sets `journal_mode = WAL`, `foreign_keys = ON` and `busy_timeout = 5000`, and runs `applyMigrations` before returning the handle. Because opening it runs DDL, build-time code must not call it (see `accent.ts` `getThemeConfig`).

### `applyMigrations`

Creates every table with `CREATE TABLE IF NOT EXISTS`, then runs the column migrations (`migrateSitesSchema`, `migrateAppsSchema`, `migrateUsersSchema`, `migrateNotificationsSchema`, `migrateSessionsSchema`). Notes on the tables:

- `tasks`, index `idx_tasks_started_at`: serves `/tasks` (the days that have tasks and one day's tasks, `lib/tasksDb.ts`) and the agent's newest-200 list, without reading every build log.
- `terminal_history`: per-folder command history for `/terminal`. The UNIQUE index `idx_terminal_history_unique` on `(actor_id, path, command)` is the whole design: recording a command is an upsert that bumps `last_used_at`, so a repeated command reorders to the top instead of appearing twice. It is scoped by `actor_id` as well as `path`: it is "my recent commands here", not a shared log (`audit_log` is the shared log). `idx_terminal_history_recent` orders by `last_used_at DESC`.
- `audit_log`, index `idx_audit_log_ts`: serves `/audit` (the days that have entries and one day's entries, `lib/audit.ts`).
- `app_folders`: operator-defined folders for visually organising apps on `/apps`. Purely cosmetic: does not affect how apps run or where their code lives. Apps reference a folder via `apps.folder_id` (nullable); deleting a folder sets the referencing apps back to NULL (ungrouped).
- `app_comments`: a free-text note per app, the Comment column on `/apps`. Keyed by name rather than an `apps` column so external apps (no `apps` row) can have one too; `deleteAppAction` removes it with the app.
- `redirects`: 301 / 302 redirect rules, one row per (domain, source path, match mode) (unique index `idx_redirects_unique`). The source of truth for `/redirects`; the agent only renders the per-domain nginx include from the rows the panel sends it (`lib/redirects.ts`).
- `networks`, `network_members`: My Networks (`lib/networks`): servers that ping each other every 10 s. The owner signs the member list (`roster_json` + `roster_sig`); every member keeps the latest signed copy and hands it on to members that are behind. `network_members` holds that list plus this server's view of each member. Times in the member and invite tables are ms since the epoch. In `network_members`: `live_name` is the name the member reports in its pings (it may be renamed after joining); `last_in_at` is its last ping that reached this server and `last_out_ok_at` this server's last ping that it answered; `alerted_at` is when the offline alert went out, NULL while it is up.
- `networks_dissolved`: networks this server owned and deleted: the final member list (dissolved, signed by this server like every other one), for a member that was offline at the time and asks later. `dissolved_at` is ms since the epoch; rows are dropped after 90 days.
- `network_invites`: one-time join codes. Only a hash of the secret is kept.
- `snapshot_links`: server snapshots: one-time links another server pulls a snapshot with (`/api/snapshot-pull/<id>`). The secret is only in the link's fragment; a hash of it is kept. The first server that uses the link with the right secret is bound to it (`client_id`) and may resume.

### `migrateSessionsSchema`

Adds `sessions.family`: one id per sign-in, carried by every token a refresh issues from it, so signing out revokes the whole chain and not only the newest pair.

### `migrateNotificationsSchema`

- `secret`: a Telegram channel's bot token, kept out of `target` so the list and the audit log only ever show the user ID. The agent adds this column too.
- `log_lines` (`INTEGER NOT NULL DEFAULT 1`): whether a webhook or Telegram channel gets the log lines of a failure (they can hold email and IP addresses). The channels that existed got them, so they keep them (the default 1); a new channel is added with its own choice.
- `last_at`, `last_event`, `last_ok`, `last_detail`: the last delivery to the channel, written by the agent: when, which event, whether it went out, and the error or a note.

### `migrateUsersSchema`

Adds `users.totp_last_step` (default 0): the last accepted TOTP time step, so a code is accepted only once.

### `migrateAppsSchema`

- `repo_url`: existing installs predate the GitHub-pull flow; the column lets the `/apps` page fetch upstream status per app.
- `folder_id`: the `/apps` folder-grouping feature. Nullable: apps without a folder render under "Ungrouped". There is no foreign key (and so no `ON DELETE` cascade or set-null) because SQLite `ALTER TABLE` cannot add a foreign-key constraint retroactively; the cleanup is handled in `deleteAppFolderAction` (it sets `folder_id` back to NULL before dropping the folder row).

- `pre_restart_command`: the approved command an update runs before the restart; NULL means off.

### `migrateSitesSchema`

Adds `mode` (default `'port'`), `folder_path` and `force_www_redirect` (default 0) when missing. When `upstream_port` is still `NOT NULL` (older schema; folder sites have no port), the table is rebuilt as `sites_new` with a nullable `upstream_port`, rows copied over (`COALESCE` for the new columns), the old table dropped and the new one renamed, all in one transaction that rolls back and rethrows on failure.

## `src/lib/domainName.ts`

Domain name helpers shared by the Add domain form and its server action (no server-only imports: the form is a client component).

### `SECOND_LEVEL`

Second-level labels under a country code that are sold as one name: `example.co.uk`, `example.com.au`, `example.com.hr`. It is not the whole public suffix list, only the shapes that are actually registered: `ac`, `biz`, `co`, `com`, `edu`, `gen`, `go`, `gob`, `gov`, `info`, `int`, `ltd`, `me`, `mil`, `ne`, `net`, `nhs`, `nom`, `or`, `org`, `plc`, `sch`.

### `registrableLabels`

How many labels the registrable name has: 3 for `example.co.uk` (three or more labels, a two-letter last label and a `SECOND_LEVEL` label before it), else 2.

### `isSubdomainName`

A name below a registrable domain (`shop.example.com`, `shop.example.co.uk`). Counting labels alone made `example.co.uk` a subdomain, so Add domain would not set up its mail or its www redirect.

## `src/lib/housekeeping.ts`

Pruning of `panel.db` tables. `DAY_MS = 24 * 60 * 60 * 1000`.

### `pruneAuthTables`

Deletes rows nothing reads any more. Both tables only ever grew:

- `sessions`: a sign-in and every keep-alive refresh add two rows. Once `expires_at` has passed, the token itself is refused before its row is looked up. Rows are deleted one day after `expires_at` (a day's margin on top).
- `login_attempts`: the limiter counts the failures of the last 15 minutes; a week (7 days) of failures is kept. Successful sign-ins are kept for `KNOWN_ADDRESS_DAYS`: they tell the limiter which addresses are the account's own (`lib/rateLimit.ts`).

The audit log is not touched here: how long it is kept is the operator's decision (`pruneByRetention`). The task history is the agent's, which deletes finished tasks after 30 days.

### `pruneByRetention`

"Keep logs for N days" (Settings > Privacy, `retentionDays()`) for what `panel.db` holds: with a limit set, audit log entries, sign-in records and finished tasks older than it are deleted. Without a limit nothing is (returns null). The shorter limits in `pruneAuthTables` stay; a limit under `KNOWN_ADDRESS_DAYS` also shortens how long an address counts as the account's own for the sign-in limiter.

The `tasks` rows are the agent's, which deletes finished ones itself after 30 days (`agent/src/ipc/tasks.rs`, `prune_old`). This is the same delete with an earlier date, for a limit under 30 days: finished rows only (status not `pending` or `running`), which the agent no longer writes to and only reads by id; a task still running is in the agent's memory and keeps its row. Both sides open `panel.db` in WAL mode with a busy timeout. `started_at` is RFC 3339 and sorts as text (`lib/tasksDb.ts`), so it is compared with an ISO string.

Returns how many rows went (`audit`, `logins`, `tasks`), or null without a limit.

### `startHousekeeping`

Runs at panel start and once a day after that (`setInterval(..., DAY_MS)`, unref'd). Started once per panel process from `src/instrumentation.ts` (guarded by `globalThis.__panelHousekeeping`). Saving the retention setting runs `pruneByRetention` right away as well (`server-actions/privacy.ts`). Each run: `pruneAuthTables`, then `pruneDissolved` (the final member lists of networks deleted here, after 90 days), then `pruneByRetention`; each of the two groups is in its own `try` so a failure in one is logged (`[housekeeping] ...`) and does not stop the other.

## `src/lib/ipMatch.ts`

IPv4 / IPv6 parsing and CIDR matching, for the panel access allowlist. Addresses are held as a `bigint` with their version.

### `parseIp`

- IPv4: no leading zeros allowed. `010.1.1.1` is 10.1.1.1 to this parser, 8.1.1.1 to one that reads it as octal, and no address at all to the agent, which left it out of fail2ban's `ignoreip` after the panel had said "Saved". Octets above 255 are refused.
- IPv6: an embedded IPv4 tail (`::ffff:1.2.3.4`) becomes two hex groups. It must be a group of its own: `::f9.1.2.3` is not an address. At most one `::`; exactly 8 groups of 1 to 4 hex digits after expansion (`::` must stand for at least one group).

### `parseCidr`

Accepts `1.2.3.4`, `10.0.0.0/8`, `2001:db8::/32`. No prefix means a single host (/32 or /128); a prefix must be 0 to 32 (IPv4) or 0 to 128 (IPv6) and a second `/` is refused.

### `cidrContains`

False across versions; otherwise compares the addresses shifted right by the host bits.

### `ipAllowed`

Whether `ip` falls in any of `entries`. Unparsable entries never match, and an unparsable `ip` is never allowed.

## `src/lib/mailboxDomains.ts`

### `mailboxDomains`

The domains a new mailbox can go on: every site and DNS zone the panel knows (the Domains page's list, lowercased, sorted), minus subdomains of another name on it. A mail domain like `shop.example.com` gets no MX/SPF/DKIM records (the agent only publishes them into a zone of that exact name) and a `mail.<domain>` certificate order that cannot pass, so the Add mailbox picker offers only this list and `createMailboxAction` refuses anything else.

## `src/lib/mcp/registry.ts`

Registers the transfer tools; `transfers.list_incoming` is read-only ([panel-transfer.md](panel-transfer.md)).

The MCP tool registry: collects the `TOOLS` arrays of every module under `src/lib/mcp/tools/`, sets each tool's `readOnly` flag and MCP `annotations`, and serves lookups to the `/api/mcp` route and the `/ai-agent` preview.

### `READ_ONLY_TOOLS`

Tools a read-only token may call: they read state and return no secrets. Anything not listed needs a full-access token, so a new tool is write-level until someone decides otherwise. Left out on purpose: `tasks.get` (task logs can hold build output and env values), `mail.track_delivery` (who mails whom), `cron.list` (every job's command line, which can hold a token or a password; the `/cron` page is for admins for the same reason) and `privacy.subject_search` (log lines and records about one person).

### `DESTRUCTIVE_TOOLS`, `IDEMPOTENT_TOOLS`, `OPEN_WORLD_TOOLS`

The sets behind the MCP annotation hints (`destructiveHint`, `idempotentHint`, `openWorldHint`). Every name in them must be a registered tool, and the two write-hint sets (destructive, idempotent) may not name a read-only tool; violations throw at module load. Read-only tools are always idempotent; `destructiveHint` is only ever true for a non-read-only tool.

### `ALL`

Order matters for the `/ai-agent` preview UI: sections render in this order, which matches the sidebar order so the page-by-page browse is intuitive (dashboard, apps, domains, sites, networks, SSL, mail, databases, services, firewall, cron, backups, SSH, tasks, privacy, IPv6).

### Load-time checks

Every tool name must be unique; a duplicate would silently shadow the earlier registration in the `BY_NAME` lookup map, so it throws (`MCP tool registry: duplicate tool name "<name>"`) at module load. `READ_ONLY_TOOLS` naming an unknown tool also throws.

### `listTools`

Every registered tool, in display order (grouped by page in section order matching the sidebar).

### `listToolsByPage`

Groups tools by page in the registry's natural order. The first time a page appears wins its display slot; used for the `/ai-agent` UI's per-page `<details>` sections.

### `getTool`

Looks up a tool by its dotted JSON-RPC name. Returns null when missing; the route handler turns that into a JSON-RPC `-32601` (method not found) error per spec.

## `src/lib/mcp/tools/apps.ts`

The MCP tools of the Apps page: `apps.list`, `apps.get`, `apps.git_status`, `apps.source_state`, `apps.create`, `apps.start`, `apps.stop`, `apps.restart`, `apps.set_domain`, `apps.update`, `apps.update_queue`, `apps.update_queue_status`, `apps.update_queue_stop`, `apps.list_commands`, `apps.run_command`, `apps.add_command`, `apps.remove_command`, `apps.list_env_names`, `apps.add_env`, `apps.replace_env`. Each is a thin adapter over `agent.apps.*`; the behaviour each one has for the AI client is spelled out in its `description` string in the code. Env values over MCP are write-only by design: nothing returns a value, nothing deletes a variable or `.env` file, and `apps.list_env_names` gives names only (`apps.getEnv`, `patchEnv`, `listEnvFiles`, `saveEnvFile` stay panel-only). History: `apps.patch_env`, `apps.list_env_files` and `apps.save_env_file` used to be tools and let an agent read every secret and overwrite any variable.

### `APPS_BASE_DIR`

`"/srv/apps"`: a hard-coded mirror of the agent's `APPS_BASE_DIR`. `source_dir` is constructed from the app name here so the AI does not have to know the convention.

### `apps.create` `call`

- Runtime: the `runtime` argument, else `"docker"` when an `image` or any build setting (`build_context`, `dockerfile`, `build_args`) is given, else the runtime `panel.db` recorded for the app, else `"node"`.
- `build`: a Docker build from Git is chosen when there is no image but build settings, or a `repo_url` for an app that is not a Docker app yet. A re-run without settings keeps the saved ones instead of resetting them to the defaults (`context "."`, `dockerfile "Dockerfile"`, no args).
- `docker` settings come from `dockerSpecFrom` (`appsDocker.ts`): what is given is laid over the settings the app has now (`agent.apps.dockerInfo`), so a re-run with only `memory_mb` keeps the image, the port and the volumes. A new app gets `container_port 0`, `memory_mb 1024`, `cpus 1`, no volumes. With nothing given they are not sent and the agent keeps the saved ones.
- `source_dir`: a build's checkout is where a Node app's is (`/srv/apps/<name>`); an image has none (`""`); a re-run on saved Docker settings keeps what `panel.db` recorded.
- `exec_start` and `env`: omitted means keep what the app already has. A re-run used to reset a custom entrypoint and wipe the env file.
- `env` is refused for an app that already exists (a `panel.db` row, a non-empty env file, or a row in `agent.apps.list()`, checked in that order so the cheap file read comes before the systemctl-backed list), so `apps.create` cannot be used to replace an env file. Only a brand-new app gets its first env this way.

### `apps.update_queue`, `apps.update_queue_status`, `apps.update_queue_stop` `call`

The ordered app update queue over MCP, the same queue as Update all and Update selected on `/apps`. `apps.update_queue` checks that `names` is an array of non-empty strings, trims them and drops repeats (first one wins, so the order is kept), then calls `agent.apps.updateAll(names)`; an empty or missing list means every panel app. The agent refuses a name it does not manage. Returns `{ task_id, added }`. In `DESTRUCTIVE_TOOLS` (apps restart on a new build) and `OPEN_WORLD_TOOLS` (git fetch, registry pulls). `apps.update_queue_status` returns `agent.apps.updateQueue()` and is in `READ_ONLY_TOOLS`. `apps.update_queue_stop` returns `agent.apps.stopUpdateQueue()` (the waiting apps are skipped, the one in progress finishes) and is in `IDEMPOTENT_TOOLS`. No extra audit row: the route's `mcp.call` row covers them.

### `apps.list_commands`, `apps.run_command` `call`

`apps.list_commands` returns `{ limited, commands }` (read-only); `commands` is empty when there is no limit. `apps.run_command` passes the command through `allowedCommand` (`src/lib/mcpCommands.ts`), then `agent.apps.runCommand`, and returns `{ task_id }`. It writes its own audit row (`apps.run_command`, target the app, the command and task id, or the refused text). In `DESTRUCTIVE_TOOLS` and `OPEN_WORLD_TOOLS`.

### `apps.add_command`, `apps.remove_command` `call`

Change the approved list through `addCommand` / `removeCommand` (`src/lib/mcpCommands.ts`) and return the list after the change, in both modes. `changeCommands` writes an `mcp.commands.update` audit row with no actor and `via=mcp` for a change or a refusal, none when nothing changed; the route's `mcp.call` row next to it names the key. There is no MCP tool for the Limited / No limit mode, on purpose. Both are idempotent; only the removal is in `DESTRUCTIVE_TOOLS`.

### `apps.list_env_names` `call`

Returns `{ names }` from `agent.apps.envNames` (agent `GET /apps/{name}/env/names`), keeping only strings. Names only, sorted and de-duplicated by the agent. In `READ_ONLY_TOOLS`.

### `apps.add_env` `call`

Appends one `BY_AGENT_*` variable through `agent.apps.appendAgentEnv` (agent `POST /apps/{name}/env/append`, see `agent/src/handlers/agent_env.rs`). Both env tools go through `envWrite`: the name and value are checked here first (`checkAgentEnvKey` or `checkReplaceEnvKey`, and `checkAgentEnvValue`, in `src/lib/agentEnv.ts`) and again by the agent, which owns the real rules. It writes its own audit row (the tool name, target `app:KEY`, never the value; an error message has a value of 8+ characters cut out in case it ever appears, shorter ones would mangle the text) next to the route's `mcp.call` row. The response is `{ ok, key, restarted: false, backup }`: the value is not echoed and nothing is restarted. The `value` property is marked `sensitive` so the AI agent page shows it as such. Not in `DESTRUCTIVE_TOOLS` (it only adds) nor `IDEMPOTENT_TOOLS` (a second identical call is refused).

### `apps.replace_env` `call`

Overwrites one existing variable by its exact name through `agent.apps.replaceAgentEnv` (agent `POST /apps/{name}/env/replace`), via `envWrite` with `checkReplaceEnvKey`. Same response shape and audit as `apps.add_env`. In `DESTRUCTIVE_TOOLS` (it replaces a value) and `IDEMPOTENT_TOOLS` (the same call twice leaves the same file).
- Always sends `skip_dns_check: true`; `issue_ssl` defaults to false and `step` to `"all"`.
- For `step` `deploy` or `all` (the steps that persist the `apps` row), a `slotConflict` refuses a port or subdomain another app holds before the agent is called, and `recordAppDeploy` records the accepted deploy (see `appRows.ts`).

### `apps.set_domain` `call`

Calls `applyAppRouting` with a null actor (the MCP caller has no panel user id) and `domain` null when omitted.

## `src/lib/mcp/tools/appsDocker.ts`

### `givesBuild`

Whether the arguments hold any build setting (`build_context`, `dockerfile`, `build_args`).

### `dockerSpecFrom`

The Docker settings `apps.create` sends, or `undefined` when nothing changes them. `saved` is what the app has now (null for a new app): every argument left out keeps the saved value, a new `image` ends a build from Git, and build settings (or a `repo_url` for a new app) without an image start one. Tested in `apps.test.ts`.

## `src/lib/mcp/tools/backups.ts`

The MCP tools of the Backups page: `backups.list` (restic snapshots), `backups.run`, `backups.status` (read-only: schedule, last result, state of the copy, without its address) and `backups.set_schedule`.

### `backups.set_schedule`, `scheduleChange`

On or off, interval, time and weekday, like the privacy settings an agent with a full key may change. SECURITY: how many backups are kept, the copy outside the server and the backup password are not arguments: with them a key could remove old backups or send them away. Tested in `backups.test.ts`.

### `backups.run`

SECURITY: the `paths` argument is intentionally NOT accepted over MCP (the input schema is empty and `agent.backups.run()` is called without paths). Arbitrary paths would let a caller back up `/etc/shadow`, `/root/.ssh`, the agent token and TLS keys into the restic repository for later exfiltration. The MCP backup always runs the server-side default path set; choosing custom paths stays a panel-session, admin-only operation. Restore is not a tool either.

## `src/lib/mcp/tools/cron.ts`

The MCP tools of the Cron jobs page: only `cron.list` (jobs the panel manages, written into `/etc/cron.d/vps-panel-*`). It is not read-only level (see `registry.ts`: command lines can hold secrets).

SECURITY: `cron.create` is intentionally NOT exposed over MCP. It writes an arbitrary command into `/etc/cron.d` that cron runs as the chosen Linux user (root by default), that is, it is root RCE by design. The MCP bearer token is a single, passwordless, internet-reachable credential with no second factor, so exposing `cron.create` there would make the token root-equivalent. Scheduling a job stays a panel-session, admin-only operation (see `createCronAction`, which calls `requireAdmin`). This mirrors the deliberate read-only exclusion already applied to the SSH write tools (`tools/ssh.ts`).

## `src/lib/mcp/tools/dashboard.ts`

Read-only system-health probes (`sysinfo`, `health`), safe to call any time. They map roughly to the cards on the `/dashboard` page.

## `src/lib/mcp/tools/domains.ts`

The MCP tools of the Domains page: `dns.list_zones`, `dns.list_records`, `dns.ns_pair`, `dns.public_check`, `dns.create_zone`, `dns.create_record`, `dns.update_record`, `domains.ipv6`, `domains.set_ipv6` (thin adapters over `agent.dns.*`; the client-facing behaviour is in each `description`). No zone or record delete is exposed.

### `dns.create_zone` `call`

After the agent creates the zone, it is inserted into `panel.db` `domains` (`INSERT OR IGNORE`), so it is listed as one of the panel's zones, as when it is added on `/domains`. Before, a zone made over MCP showed there as a foreign zone to adopt, and Add mailbox did not offer it.

### `domains.set_ipv6` `call`

`enabled` is required; a missing boolean throws `missing required boolean argument: enabled`.

## `src/lib/mcp/tools/ipv6.ts`

Settings > DNS & SSL > IPv6 over MCP (`ipv6.status`, `ipv6.set`). One zone's switch is `domains.ipv6` / `domains.set_ipv6` in `tools/domains.ts`.

### `ipv6.set` `call`

The `/api/mcp` route does not enforce a schema's `enum`, so `new_domains` is checked here (`on` or `off`). At least one of `address` and `new_domains` must be given; `address` is trimmed and an empty string means automatic.

## `src/lib/mcp/tools/mail.ts`

The MCP tools of the Mailboxes page: `mail.list_domains`, `mail.list_mailboxes`, `mail.mailbox_usage`, `mail.create_domain`, `mail.ensure_ssl`, `mail.create_mailbox`, `mail.update_mailbox`, `mail.list_aliases`, `mail.create_alias`, `mail.track_delivery` (default 3 days), `mail.ip_settings`, `mail.ip_check`, `mail.domain_dns_check`, `mail.set_default_ip_protocol`, `mail.set_domain_ip_preference`. Thin adapters over `agent.mail.*`; passwords are marked `sensitive` in the schemas. `force` is only sent when it is `true`.

### `mail.create_mailbox` `call`

A 404 from the agent means the domain is not a mail domain yet; the answer says to run `mail.create_domain` first.

### `requireOneOf`

The `/api/mcp` route does not enforce a schema's `enum`, so the enum is checked here (`argument <key> must be one of: ...`). Used for `protocol` and `preference`.

## `src/lib/mcp/tools/privacy.ts`

Settings > Privacy over MCP (`privacy.status`, `privacy.set`, `privacy.subject_search`, `privacy.subject_erase`). It runs the same code as the panel's forms (`lib/privacy.ts`), with no panel user as the actor (`null`). Messages thrown here go to the audit log, so none of them repeats an email address or IP address.

### `privacy.status` `call`

Returns the stored settings with the agent's `parts` and `notes`; when the agent could not be asked, `parts` and `notes` are empty and `agent_error` is set.

### `privacy.set` `call`

- `retention_days` 0 means no limit (null). A retention lower than the current one deletes data at once, so it is refused unless `confirm_delete` is true.
- After saving, a retention change runs `pruneByRetention()` at once (`deleted_from_panel` reports the audit entries, sign-in records and finished tasks removed).
- `server_geo` is the panel's alone; the other three settings (`log_ip`, `log_query`, `retention_days`) are the agent's to apply, so `applyPrivacy` is called only when one of them changed. `applied` false with `apply_error` means the settings are saved but the server could not be brought to them.

## `src/lib/mcp/tools/services.ts`

The MCP tools of the System services page: `services.list` and `system.services` (core service health for the first-run wizard).

Services are READ-ONLY in v1. Restart and stop are intentionally NOT exposed: stopping `vps-panel.service` or `nginx.service` over MCP would take the panel offline and lock the AI out of recovering from its own mistake. Once there are per-tool unit allowlists this can be reopened for non-critical units (for example quick-install Docker containers).

## `src/lib/mcp/tools/sites.ts`

The MCP tools for nginx sites on the Domains page: `sites.list`, `sites.status`, `sites.create`, `sites.update`, `sites.get_nginx_custom`, `sites.set_nginx_custom`. No site delete is exposed.

### `sites.get_nginx_custom`, `sites.set_nginx_custom`

Read and replace the custom nginx directives of a site or app domain (see `agent/src/handlers/nginx_custom.rs`). `set` takes the whole text (empty removes it); the agent refuses text that nginx -t rejects and keeps the old config. `get` is read-only; `set` is marked destructive and idempotent in the registry.

### `routeArgs`

The routing fields from the arguments: `mode` required, `upstream_port` and `folder_path` null when absent, `force_www_redirect` default false, `issue_ssl` default true.

### `recordSite`

Writes the `panel.db` `sites` row for a site the agent just created or changed, as the `/domains` forms write it (an upsert; `upstream_port` only for port mode, `folder_path` only for folder mode). Without it a site made over MCP showed on `/domains` as a vhost the panel does not manage, `apps.set_domain` refused it as a routing slot, and a changed port left the slot pickers on the old one. When the agent returned an SSL task, `last_ssl_error` is cleared and `pollSslTaskAndReconcile` follows the task.

### `sites.update` `call`

As on `/domains`: a site bound to an app keeps its port, because the bound app's unit carries that port. Changing the mode or port of a bound site throws `<domain> is bound to app "<name>" on port <port> - move the app with apps.set_domain first, or keep the port`.

## `src/lib/mcp/tools/ssh.ts`

The MCP tools of the SSH keys page: `ssh.list_keys` and `ssh.get_server_config`.

SSH tools are READ-ONLY in v1. Adding or removing public keys, writing `authorized_keys`, generating keypairs and reading private keys are all intentionally excluded: those are credential-issuance operations that should not be delegated to an AI without an explicit second-factor flow, which does not exist yet.

## `src/lib/mcp/types.ts`

### `Tool`

One agentic tool exposed over MCP. Tools are grouped by panel `page` so the operator can scan them in the `/ai-agent` preview UI by area (Apps, Mailboxes, Domains, ...). The dotted `name` is the JSON-RPC identifier external clients use in `tools/call`. Implementations are thin adapters over `src/lib/agent.ts`: they marshal a typed slice out of the `args` object, delegate to the agent client, and return the raw JSON for the route handler to wrap into the MCP `content` envelope.

- `page`: the sidebar page this tool surfaces under. Used for grouping in the `/ai-agent` preview and for any future per-token page scoping. Matches the sidebar label (for example `"Apps"`, `"Mailboxes"`, `"Domains"`).
- `name`: dotted JSON-RPC name, `<area>.<verb>`, for example `"apps.list"`. Must be unique across the whole registry (checked in `registry.ts`).
- `description`: a single-sentence description shown to the AI client.
- `inputSchema`: JSON Schema for the arguments, sent to clients in `tools/list`. The original comment said the route validates `tools/call` arguments against it and answers `-32602` before `call` runs; the route does not (it only sends `-32602` when `params.name` is not a string). Each tool checks its own arguments with the helpers below, and enums by hand (`requireOneOf` in `tools/mail.ts`, the `new_domains` check in `tools/ipv6.ts`).
- `call`: the implementation. It receives the arguments unchecked and must validate them itself. Returns any JSON-serialisable value; the route handler stringifies it into the MCP `content[0].text` envelope. A thrown error becomes an MCP `isError: true` result.
- `readOnly`: set by the registry from `READ_ONLY_TOOLS`: callable with a read-only token.
- `annotations`: the MCP hints (`ToolAnnotations`: `readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`), also set by the registry.

### `ToolProperty`

- `items`: for `type="array"`.
- `properties`: for `type="object"`.
- `default`: defaults and examples surface in the `/ai-agent` preview UI; the MCP client may also relay them to the model.
- `sensitive`: when set, the preview UI flags the field as sensitive (for example it will not surface in copy-as-curl snippets). Not part of the JSON Schema spec: stripped before sending to MCP clients.

### Argument helpers

`requireString` pulls a typed string out of a `Record<string, unknown>` and throws a stable error if it is missing, empty or the wrong shape (`missing required string argument: <key>`). The route handler turns thrown errors into MCP `isError: true` responses. The same holds for `optionalString`, `requireNumber` (finite numbers only), `optionalNumber` and `optionalBoolean`; the optional ones treat `undefined` and `null` as absent and throw `argument <key> must be a <type>` for a wrong type.
