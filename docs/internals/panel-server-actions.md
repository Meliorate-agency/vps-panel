# Panel server actions

This is the per-file reference for the panel's server actions, the 32 `"use server"` modules under `src/server-actions/`. It holds what the source comments of these files used to say before comments were removed from source, anchored to file and symbol. `docs/INTERNALS.md` is the overview; read it first for how the panel, the agent and the database fit together.

General conventions that apply to almost every file below: an exported action starts with `requireSession()` (reads) or `requireAdmin()` (writes), because Server Functions POST to the page they sit on (exceptions are named in their file's section: `auth.ts` sign-in, and `tailscale.ts` / `users.ts`, which check the role after `requireSession()`; `appComments.ts` and `appFolders.ts`, documented in `panel-lib-2.md`, let any session make their display-only writes); actions that the UI shows an error for return a discriminated `{ ok: true } | { ok: false, error }` result instead of throwing, because Next replaces a thrown server-action error message in a production build; every export of a `"use server"` module must be `async`, even when the work is a synchronous SQLite read (Next.js Turbopack rejects sync exports at build time).

## `src/server-actions/apps.ts`

Server actions for panel-managed apps (Node apps under `/srv/apps/<name>` run as systemd units, and Docker apps): deploy, routing, lifecycle, Git and image update checks, env files.

### `RoutingOutcome`

What a domain change did, returned to the Domain form on `/apps/<name>`.

- `state`: `"assigned"` or `"unassigned"`.
- `domain`: the slot the app is on now, or, after an unassign, the one that went dark.
- `port`: the slot's port.
- `bound`: assign only. True when the app came up on the new port within the wait window.
- `log`: the journalctl tail, filled when `bound` is false.

### `AUTO_CHECK_KEY`, `getAutoCheckUpdates`, `setAutoCheckUpdatesAction`

Setting key `"apps.auto_check_updates"`. When true (the default; anything but the string `"false"` reads as true), `/apps` runs a `git fetch` for every panel-managed app on each page load to fill the Git column. That is N network round trips per render, so an operator with many apps can turn it off and check individual apps on demand with the per-row Check button instead. The setter is admin-only, writes audit action `apps.auto_check_updates` with message `enabled` / `disabled`, and revalidates `/apps`.

### `refreshGitStatusAction`

Runs one app's `git fetch` comparison (`agent.apps.gitStatus`). It backs the Updates column's Check button when the page-load auto-check is off, and Retry fetch in its popover after a failed check. It only reports; nothing is pulled.

### `deployAppAction`

The Node deploy form. A form with `runtime=docker` is handed to `deployDockerApp`.

- `envChangedMeanwhile` compares the saved variables with the text the form opened with (`env_before`); when they were changed elsewhere, or cannot be read, nothing is saved and the operator is told.
- `env`: only a form that has an `env` field replaces the env file. The deploy form has none, and sending `[]` used to make the agent empty `/etc/vps-panel/apps/<name>.env` (and the build's variables) on every deploy; `undefined` keeps the file.
- `step`: comes from the clicked submit button's value (`name="step"`). It is validated against the allowed set `pull`, `install`, `build`, `deploy`, `all` (anything else becomes `all`) to keep junk out of the agent request body.
- Defaults: `exec_start` `/usr/bin/npm start`, `runtime` `node`; `subdomain` is lowercased.
- `persistsRow`: only the `deploy` stage (or the full pipeline `all`) persists the app row to panel.db (`recordAppDeploy`) and checks `slotConflict` first. `pull`, `install` and `build` are "preview" stages that do not commit the operator to anything visible in `/apps` yet.
- Audit action is `apps.<step>`.

### `deployDockerApp`

The Docker form (a new app, or Settings on a Docker app's page). Steps from a registry (`source=image`): `pull`, `deploy`, `all`. Built from Git (`source=git`): `pull`, `build`, `deploy`, `all`. Default step `deploy`. The `env` field is always on that form, so it replaces the env file.

- `memory_mb` and `cpus`: an emptied field means the default (1024 MB, 1 CPU), not 0, because 0 means "no limit".
- `volumes`: one per line. Build from Git: `context` defaults to `.`, `dockerfile` to `Dockerfile`, build args parsed like env.
- `source_dir`: a build's checkout lives where a Node app's would, `/srv/apps/<name>`; empty for an image app.
- `issue_ssl: false` (and `skip_dns_check: true` beside it): the `/domains` site owns the name's vhost and certificate, not the app deploy.
- Refusals before calling the agent: image app without an image ("Enter an image, e.g. louislam/uptime-kuma:1"), Git app without a repository URL on `pull`/`all`, and `deploy`/`all` without a container port in 1..65535.
- Persists the row (after `slotConflict`) only on `deploy`/`all`, then revalidates `/apps/<name>`.

### `dockerImageInfoAction`, `dockerBuildInfoAction`

`dockerImageInfoAction(image)`: what a pulled image declares, so the Docker form can fill in the port and the folders to keep. `dockerBuildInfoAction(name)`: what an app's last build from Git declares (port, folders). Both call `agent.docker.imageInfo`.

### `refreshImageStatusAction`

Asks the registry (through `agent.apps.imageStatus`) whether a Docker app's image has a newer build.

### `deleteAppAction`

Redirects to `/apps` once the app is gone. A refusal from the agent comes back as `{ ok: false, error }` for the dialog, because thrown its message would be replaced by Next in a production build. On success it deletes the `apps` and `app_comments` rows; `wipe` decides whether the agent removes the folder and data. When the agent could not remove the folder (`folder_kept`), the app is gone all the same and `/apps?folder_left=<name>` says that the folder is still there.

### `getAppRepoUrl`

Looks up the saved repo URL for an app from the panel's own SQLite (the `repo_url` column, written on deploy by the `INSERT ... repo_url` of the app row); the agent does not need to know it. Returns null when the app was deployed before the `repo_url` column existed or was added without a URL. It is `async` only because `"use server"` modules require every export to be async (Turbopack rejects sync exports at build time).

### `repoUrlProblem`

Why root's git would refuse this Repository URL, or null. It is the same rule as `check_repo_url` in `agent/src/handlers/apps.rs` (`is_safe_git_url`, then `misused_alias_hint`): change the two together. The agent only applies it when the URL is used (pull, update, the update check), which is long after the form said Saved, so the panel checks at save time.

- Safe: at most 1024 UTF-8 bytes, none of the characters space `;` `|` `&` `$` backtick newline, and either `https://`, `http://`, or scp-like (contains `@` and `:` and does not start with `/`).
- The second check catches the SSH config Host alias written as the user (`alias@github.com:...`) instead of as the host (`git@alias:...`). Only the scp-like form (no `://`) has the user before the first `@`. For hosts `github.com`, `gitlab.com`, `bitbucket.org` with a user other than `git`, the message suggests `git@<user>:<path>` if the user is a Host alias from `/root/.ssh/config`.

### `updateAppRepoUrlAction`

Validates with `repoUrlProblem`. An empty value stores null (the operator wants to disconnect); a non-empty one is kept as is. Audit `apps.repo_url.update`, message the URL without a login in it (`withoutLogin`) or `(cleared)`.

### `getAppBeforeRestart`, `updateAppBeforeRestartAction`

The command an update runs before the restart (`apps.pre_restart_command`, empty means off). Admins only; the value must be on the approved list. Audit `apps.before_restart.update`.

### `getAppEntrypoint`

The app's current ExecStart from panel.db. Falls back to the deploy-form default `/usr/bin/npm start` so the editor always has a sensible starting value.

### `updateAppEntrypointAction`

Rewrites the app's systemd ExecStart through the agent (`agent.apps.setEntrypoint`, which also restarts it), then persists the new value to panel.db so the record matches what is running. An empty value is refused.

### `appLifecycleAction`, `startAppAction`, `stopAppAction`, `restartAppAction`

systemd lifecycle actions. They return an `ActionResult` instead of throwing so `<AppServiceControls>` can show the real agent error inline (a thrown server-action error is masked by Next in production). They revalidate `/apps/<name>` on both paths: even a failed start/stop can leave the unit in a new state (e.g. "failed") that the status badge should reflect.

Start and restart of an unassigned app (`isUnassigned`) are refused here with "No domain assigned - pick a routing slot in the Domain section first." The agent refuses too (409); answering here keeps the audit log free of a failed attempt for something the UI already greys out. Stop is always allowed.

### `isUnassigned`

`port = 0` in the `apps` row is the unassigned marker written by `applyAppRouting` (`src/lib/appRouting.ts`). A missing row is not unassigned.

### `setAppDomainAction`

The Domain form on `/apps/[name]`. The `slot` field is `"<domain>|<port>"`, or `""` for "No domain". Only the domain part is used: the port is re-read from the sites row by `applyAppRouting`, never trusted from the form. Revalidates `/apps`, `/apps/<name>` and `/domains`.

### `updateAppAction`

One-click "pull latest + reinstall + restart" for a panel-managed app. Wraps `agent.apps.update`, which spawns a task on the agent side, and returns the task id so the caller can redirect to `/tasks/<id>` and stream the live log. Errors come back through the discriminated result so the popover can render an inline error without throwing on the client.

### `updateAllAppsAction`

Update all: the agent checks every app one at a time and updates each one that has something new (new commits, a newer image), never two at once. A queue that is already running keeps going; apps not in it yet join it. Audit message lists the queued apps or says `nothing new to queue`. No `revalidatePath`: the client refreshes on its own after the start, so the action answers without waiting for a page re-render.

### `updateSelectedAppsAction`

Update selected: the same queue as Update all, but only for the apps ticked on `/apps`, in the order they were ticked (`agent.apps.updateAll(names)`; the agent keeps that order and rejects a name it does not manage). Admin only. If a queue is already running, the apps join the end of it. Audit action `apps.update_selected`. No `revalidatePath`, same reason as Update all.

### `appUpdateQueueAction`, `stopAppUpdateQueueAction`, `dismissUpdateAllResultAction`

- `appUpdateQueueAction`: the Update all queue as it stands, for the strip on `/apps` while it runs (session only).
- `stopAppUpdateQueueAction`: takes the apps still waiting out of the queue; the one in progress finishes.
- `dismissUpdateAllResultAction(taskId)`: hides the last Update all result on `/apps` until the next run by storing the task id in setting `apps.update_all_dismissed`. Ignores anything that is not a 36-character `[0-9a-f-]` id.

### `restartExternalAppAction`

External apps (drift-detected from `/srv/apps/`) have a systemd unit named `<name>.service`, without the `vps-app-` prefix, so the panel-managed restart endpoint cannot reach them. It goes through the generic systemd action endpoint (`agent.services.action`) instead, which accepts any unit name with the start|stop|restart whitelist. It revalidates `/apps` on failure too, because a refused restart can still leave the unit in another state.

### `listAppEnvFilesAction`

Lists every `.env*` file inside the app's source directory (the files the app's own framework loads, e.g. Next.js `.env.local`) with content and full path. Used by the `EnvFilesEditor` on the app detail and deploy pages.

### `saveAppEnvFileAction`

Creates or overwrites a `.env*` file inside the app's source directory, then optionally restarts the app. `path` is relative to the source dir; the agent locks it to a `.env*` path that cannot escape the folder. The audit row records the path and byte count only (`bytes: content.length`), never the secret values.

### `deleteAppEnvFileAction`

Deletes a `.env*` file from the app's source directory through the agent, which locks `path` the same way. The audit row records the path only, never file contents.

### `checkAppSourceStateAction`

Probes whether `/srv/apps/<name>/` exists and has entries. The deploy form uses it to disable the Deploy button until the operator has pulled (or otherwise filled) the source folder; Deploy would otherwise write a systemd unit pointing at an empty folder. Returns the agent's classification verbatim (`"missing"`, `"empty"`, `"populated"`), with a quiet null fallback on transport errors so the client can treat any failure as "unknown" without throwing. The name is checked first with `isAppName` (`apps/appName.ts`, the agent's rule), rejecting early so a 400 does not show up in the network log while the operator is mid-keystroke.

### `envFromForm`

Reads the `env` field with `readEnvText` (`apps/envText.ts`): a line that is not `NAME=value` refuses the whole save and is named by its number. No field, or an empty one on a form that did not show the saved text, means "leave the variables as they are".

## `src/server-actions/auth.ts`

Sign-in, sign-out, TOTP enrollment and verification, password and email change for the signed-in account.

### `loginAction`

- Runs `syncAdminFromEnv()` first. Email is trimmed and lowercased.
- `remember`: HTML checkboxes only submit a value when checked, so anything truthy means the operator ticked "Remember me"; it is passed as a boolean to `issueSession`, which extends the cookie lifetime to 30 days.
- Rate limit: `checkLogin(ip, email)` first. Then the attempt is recorded as a failure right away with `recordLoginAttempt(ip, email, false)`, before anything is awaited, so attempts sent at once cannot all get past the limit while the first one is still being verified. Only a correct password calls `markLoginSucceeded(attempt)`.
- Unknown email: runs the same argon2 work as a real check (`verifyPassword(await dummyPasswordHash(), password)`) so the response time does not tell whether the email has an account. Both an unknown email and a bad password answer "invalid email or password" (audit `login.fail` with message `no such user` / `bad password`).
- A user with `totp_enabled` gets a session marked `needsTotp` and is redirected to `/totp`; otherwise to `/dashboard`. Audit `login.ok`, message `remember=1` when remembered.

### `logoutAction`

Revokes every token of this sign-in with `revokeSessionFamily` on the access `jti` and on the `refreshJti`: the refresh token, which could otherwise still be traded for a new session, and the access tokens that earlier refreshes replaced. Then clears the cookies and redirects to `/login`.

### `fullSession`

The session for the account actions below, or null. A session that still owes its TOTP code (password accepted, second factor not yet) does not count: with the password alone it could otherwise enroll a new authenticator or change the password and email. Used by `startTotpEnrollAction`, `confirmTotpEnrollAction`, `changePasswordAction` and `changeAdminEmailAction`.

### `startTotpEnrollAction`

Stores a new secret only for an account without two-factor (`UPDATE ... WHERE totp_enabled = 0`). Starting over on an enrolled account used to replace its secret and switch TOTP off on the spot, confirmed or not; now it answers "Two-factor authentication is already on for this account." Returns the secret, the `otpauth` URI and a QR data URL.

### `confirmTotpEnrollAction`

Needs a pending enrollment (secret set, not enabled). A valid code sets `totp_enabled = 1` and records the code's step in `totp_last_step`.

### `verifyTotpAction`

The second-factor page. Accepts a session that still needs TOTP (uses `getSession`, not `fullSession`).

- Rate limited with `checkLogin(ip, "totp:<email>")`.
- Replay protection: a conditional `UPDATE users SET totp_last_step = ? WHERE id = ? AND totp_last_step < ?`. Only a step newer than the last accepted one counts, which also settles two concurrent submissions of one code. A reused code answers "that code was already used - wait for the next one" (audit message `code already used`).
- On success it revokes only the session pair this sign-in used while it waited for the code (`revokeSession` on `jti` and `refreshJti`). Revoking every session of the user here used to sign out their other devices each time they signed in on one more.
- The new session carries the Remember-me flag (`s.remember`) from the pre-TOTP session; otherwise an operator who ticked the box would drop back to the default session TTL after passing the second factor, which defeats remember-me.

### `changePasswordAction`

New password at least 12 characters; the current one must verify. After storing the new hash it revokes every session of the user (`UPDATE sessions SET revoked = 1 WHERE user_id = ? AND revoked = 0`): whoever held a session under the old password (often the reason it is changed) must not keep it. This browser then gets a new session (keeping `remember`) in place of the revoked one.

### `changeAdminEmailAction`

Validation: required, no whitespace, an `@` that is neither first nor last, at most 254 characters, different from the current one, and not owned by a different user ("another user already has that email"). After the update it revokes every session of the user and clears this browser's cookies: the JWT carries the email as a claim, so live sessions would show the old email in the Topbar until the next login and the audit log would attribute new actions to the stale claim. Forcing a re-login keeps the JWT and the database in sync. Audit `admin-email.change`, message `from <old email>`.

## `src/server-actions/backups.ts`

Backups: run, restore, schedule, the copy outside the server and the backup password.

- `runBackupAction`: returns the agent's refusal (e.g. a backup already running) as `{ ok: false, error }` instead of throwing it into the page's error screen. The message is `agentErrorMessage(e)` with a leading `conflict: ` or `invalid input: ` stripped.
- `restoreBackupAction(snapshot, target)`: like `runBackupAction`, returns the refusal instead of throwing it. Audit target `<snapshot>-><target>`.
- `saveScheduleAction`, `testOffsiteAction`, `saveOffsiteAction`, `turnOffOffsiteAction`: admin only, checked by the agent, audited without the keys, errors as plain sentences (`plainError`).
- `showBackupPasswordAction(password, totp)`: `confirmUser` first (its own rate limit bucket `backup-password`), audited each time.

## `src/server-actions/cron.ts`

Cron job create and delete through the agent.

- `createCronAction`: `user` defaults to `root`, an empty label is omitted. On error it returns the agent's sentence (`agentErrorMessage` with `conflict: ` / `invalid input: ` stripped), not the raw `agent 400: {json}`.
- `deleteCronAction(id)`: returns the agent's refusal; thrown, its message is replaced by Next in a production build and the operator gets the page's error screen.

## `src/server-actions/databases.ts`

MariaDB users, databases, grants, passwords and SQL dump import, all through the agent.

### `DbOp`

The operation a `friendlyDbError` call is translating: `create_user`, `create_database`, `drop_user`, `drop_database`, `grant`, `revoke`, `set_password`.

### `unwrapAgentError`

Pulls the agent's body out of `agent <status>: <body>`, takes its JSON `error` field when the body is JSON (a non-JSON body is left as is), then unwraps the agent's own `mariadb: Server error:` prefix with its optional backtick wrapper, or an `invalid input: ` prefix, so only the bare message is left.

### `friendlyDbError`

Translates MariaDB error text into one-line operator-friendly messages; falls back to the unwrapped message when the code is not recognized.

- 1396, `Operation CREATE|DROP|RENAME|ALTER USER failed for 'name'@'host'`: CREATE means the user already exists ("User 'x'@'h' already exists."); DROP, RENAME, ALTER mean it does not exist (e.g. changing the password of a user@host that is not there) ("User ... does not exist.").
- 1007, `Can't create database '<name>'; database exists`: "Database '<name>' already exists."
- 1008, `Can't drop database '<name>'; database doesn't exist`: "Database '<name>' does not exist."
- 1141, there is no such grant defined for the user, e.g. the grant was already revoked in another tab and the chip clicked again: "That grant no longer exists."
- 1064, SQL syntax error: should not happen, kept for completeness: "SQL syntax error in the panel - please report this."

The raw message (not the friendly one) goes to the audit log.

### `createDbUserAction`

`host` defaults to `localhost`. A blank password means "generate one" (the agent returns it as `initial_password`). A typed password is used exactly as typed: trimming it used to set a different password from the one the form showed.

### `createDatabaseAction`, `grantAction`

Plain agent calls with friendly errors. `grantAction` defaults `privileges` to `ALL PRIVILEGES`; audit target `user@host->database`.

### `deleteDbUserAction`, `deleteDatabaseAction`

The delete actions return the refusal instead of throwing it: Next replaces a thrown server-action error's message in a production build, so the dialog used to show a generic text in place of "User ... does not exist".

### `revokeDbGrantAction`

Revokes a user's database-level grants on one database. Bound to the x on the Granted-users chips; returns an `ActionResult` (never throws) so the chip component can render the error inline in its confirm dialog. Audit target `user@host -x database`.

### `prepareSqlImportAction`

Makes sure the staging folder `sql-dumps` exists in the Drive root (`agent.files.mkdir("drive", "", "sql-dumps")`). Uploads land there through the existing `/api/files/upload` route, which reuses the nginx streaming carve-out, so this is the only preparation the import form needs. An `agent 409` means the folder is already there, which counts as success.

### `importSqlDumpAction`

Starts the import of an already staged dump and returns the agent task id so the form can stream the live log; the import keeps running even if the browser goes away. Audited at dispatch (`db.import`, target `drive:<path> -> <database>`, message `drop_first` when set); the outcome lives in the task log on `/tasks`.

Input fields:

- `path`: relative to the Drive root, e.g. `sql-dumps/backup.sql`.
- `targetDb`: target database, for headerless dumps only (dumps that do not name their database).
- `createTarget`, `dropFirst`: default false.

### `setDbUserPasswordAction`

An empty password lets the agent generate one; the result carries the password that was set.

## `src/server-actions/domains.ts`

DNS zones and records (PowerDNS through the agent), the panel's `domains` table, and the whole-domain delete cascade.

The actions a button runs directly (Disable DNS = `deleteZoneAction`, Adopt = `adoptZoneAction`, DNSSEC sign = `signZoneAction`, `deleteRecordAction` and the cascade `deleteDomainAction`) return a failure as `{ ok: false, error }`: thrown, the message is replaced by Next in a production build and the operator gets the page's error screen instead of the agent's reason.

### `deleteZoneAction`

Deletes the PowerDNS zone, and only then the `domains` row. Revalidates `/domains` and `/domains/<zone>`.

### `isDuplicateZoneError`, `enableZoneAction`

`enableZoneAction` lowercases the zone, seeds it with the server's IP from `getServerAddress()` (when known) and inserts the `domains` row (`INSERT OR IGNORE`). When PowerDNS answers a duplicate (`isDuplicateZoneError`: the message contains both `Duplicate entry` and `name_index`), the zone already exists there, so it falls back to adopting it: inserts the row and audits `dns.zones.adopt` with message `fallback from enable: zone already in PowerDNS`.

### `adoptZoneAction`, `adoptZoneActionForm`

Adopt inserts the `domains` row for a zone that already exists in PowerDNS; it refuses ("zone not present in PowerDNS") when `agent.dns.listZones()` does not list it (when the zones cannot be read it says so and changes nothing). The form variant reads the `zone` field.

### `reconcileZoneAction`

Runs the agent's reconcile; the audit message summarizes it as `+added -removed ~updated =unchanged extras:non_standard_extras`.

### `deleteDomainAction`

The cascade delete of a whole domain. Ordered steps:

0. Refusal: the cascade wipes every site vhost under the zone. If one of them is an app's routing slot (an `apps` row whose `subdomain` is the zone or ends in `.<zone>`; `%` and `_` are escaped in the LIKE pattern), the app must be unassigned first, otherwise its unit keeps listening for a name that no longer routes anywhere. It redirects to `/domains?error=...` with "<zone> still routes to an app: <subdomain> (app <name>), ... Remove the domain on the app page first."
1. Sites: it collects every nginx vhost under the zone, both the panel `sites` rows and the agent's list, so the cascade also wipes agent-only files (the `mail.<zone>` ACME helpers, manually deployed external vhosts, etc.), not just panel rows. When the agent's list cannot be read, nothing is deleted. Otherwise `/domains` kept showing a "parent only" synthetic apex with an orphan "Remove from agent" row under it after the cascade. From the agent list only kinds `site` and `external` are taken, mirroring the UI's `canRemove` logic in the domains `page.tsx`: the panel-host vhost cannot be deleted through `/sites/:domain` (the agent refuses), and app vhosts are managed through `/apps`, so removing them here would orphan the backing systemd unit. Each site is deleted on the agent; a 404 (the vhost was not on disk) is treated as missing and the loop keeps going so the panel rows are still purged. Each site's `sites` and `redirects` rows are deleted as soon as the server no longer has that site: left for step 3, a failure further down used to keep the rows of every site removed up to then, so `/domains` listed sites, and `/redirects` rules, that nothing served any more. A non-404 failure stops the cascade with "Could not remove the site <domain>: <msg>" plus `(already removed: a, b)` naming the sites already gone.
2. DNS: drops the PowerDNS zone, which wipes the zone and every record inside it (apex A, www, mail, ns1, ns2, MX, SPF, DMARC, DKIM TXT, ...), so subdomain records need no separate enumeration. A 404 counts as missing; any other failure stops with "Could not remove the DNS zone ..." plus the already removed list.
3. Panel rows: purges the `sites` and `redirects` rows for the apex and every subdomain, and the `domains` row. Mailboxes, DKIM key files, `/var/vmail` data and any Let's Encrypt certificate under `/etc/vps-panel/certs/` are intentionally left in place: the operator may add the domain again later and wants the mailbox archive and the reusable certificate to survive.

Audit `domain.delete_cascade` with `sites_deleted=N site=<deleted|missing> dns=<deleted|missing>`. A warning from the agent (files removed, nginx not reloaded) goes to `/domains?warning=...`.

### `signZoneAction`

DNSSEC-signs the zone on the agent, then sets `domains.dnssec = 1`.

### `createRecordAction`

`type` defaults to `A` and is uppercased. An emptied TTL field means the default (the agent's 3600), not 0, so it is sent as undefined. `prio` defaults to 0.

### `updateRecordAction`

Only fields the form carries are sent:

- `type`: only when the user actually changed it (submitted type differs from the hidden `original_type`). Re-sending an unchanged (or browser-substituted) type is how an SOA edit once turned into an A record.
- `prio`: an empty priority arrives as `""`, not null; it is treated as "leave unchanged" so non-MX records are not forced back to 0 on every edit. A numeric prio is sent only when one was typed.
- `name`: `@` is valid (the apex), so an empty string is passed through and the agent treats empty and `@` the same. The field is skipped only when the form did not include it at all.
- `disabled`: `"on"` is true, `"off"` is false, absent leaves it.

### `deleteRecordAction`

Deletes one record by id; failures returned, not thrown.

## `src/server-actions/files.ts`

Server actions behind `/files`. Every one is admin-only and audited with the ABSOLUTE path, not the root-relative one: an audit row reading `apps: foo` is useless six months later, `/srv/apps/foo` is not. The agent owns all path validation (jail escape, protected paths, name rules); these actions do not second-guess it, they only surface its error text.

### `fail`

Returns the failure arm only (`{ ok: false, error }`), so it composes with the actions that return a richer success shape (`{ ok: true, listing }`), not just `{ ok: true }`. The error is the agent's sentence (`agentErrorMessage` with `conflict: ` / `invalid input: ` stripped), not `agent 400: {"error":"invalid input: ..."}`.

### `abs`, `rootPathOf`

`abs(rootPath, rel)`: the absolute path of `rel` inside the root, for audit rows (leading slashes of `rel` dropped; an empty `rel` is the root itself; a root of `/` does not double the slash). `rootPathOf(rootId)` looks the root's path up in `agent.files.roots()`, falling back to the id.

### `listDirAction`

Re-reads a directory. The browser calls it after every mutation instead of a full route refresh, so the listing updates without a navigation.

### `createFolderAction`, `createFileAction`, `renameAction`

Plain agent calls, audited `files.mkdir`, `files.create`, `files.rename` (target `<abs path> -> <new name>`), revalidating `/files/<root>`.

### `moveAction`

Drag-and-drop move. The agent reports partial success (`moved` plus `errors`) and so does this action: a five-item drop where one name collides should land the other four and say so ("Moved N, failed M: ..."), not roll back.

### `trashAction`

Delete means move to the agent's trash, recoverable for 30 days. Partial success is reported the same way ("Moved N to Trash, failed M: ..."). The audit target lists the absolute paths, cut to 500 characters.

### `listTrashAction`, `restoreAction`, `emptyTrashAction`

`restoreAction` audits the path the item was restored to (`restored_to`). `emptyTrashAction` audits target `all`.

### `purgeTrashAction`

Permanent. This is the only endpoint in `/files` that actually destroys data; the agent's 30-day purge loop does the same thing on a timer.

## `src/server-actions/firewall.ts`

UFW ports and fail2ban control.

### `PortActionResult`, `firewallPortAction`

The port form's result. `needsForce`: the agent refused to block a port the server needs (sshd's port, 80 or 443) or to allow a database port to everyone, and `intent` says which; the operator may confirm and send it again with force.

- Port must be 1..65535, `intent` `allow` or `deny`, `proto` defaults to `tcp`.
- `force=1` is only sent by the form's "Block it anyway" button, and only counts for `deny`. A forced block is audited with message "blocked after confirming the agent's warning".
- A 409 on an unforced deny means the agent refused because the server needs this port: nothing changed, the operator decides, so the result carries `needsForce: true`.

### `failed`

The button actions below (`unbanIpAction`, `unbanAllAction`, `enableUfwAction`, `restartFail2banAction`, `toggleFail2banAction`) return a failure as `{ ok: false, error }` through this helper, which also writes the error audit row. Thrown, the message is replaced by Next in a production build and the operator gets the page's error screen instead of the agent's reason.

### `enableUfwAction`

Sends `ssh_from` to the agent: `ask` first, then `anywhere` or `rules` from the button the operator picked. A 409 on `ask` comes back as `limitedSsh: true` with the agent's sentence.

### `unbanAllAction`

Revalidates `/firewall` on failure too: some of the bans may be gone already.

### `fetchFailedByIpAction`

Session-only read of a jail's failed attempts grouped by IP.

### `toggleFail2banAction`

Toggles the fail2ban systemd unit. The page binds the current state into the form when rendering so the action knows which direction to flip:

- `currentlyActive = true`: stop, then disable (the operator wants the service off).
- `currentlyActive = false`: enable, then start (the operator wants it on).

Stopping pairs with disable so the next reboot does not silently bring fail2ban back; starting pairs with enable so it survives a reboot. On failure it still revalidates, because the first of the two steps may have gone through. Audit target `on` / `off`.

## `src/server-actions/hostname.ts`

### `LABEL`, `setServerHostnameAction`

Sets the server's own hostname (Settings > Server). The checks mirror the agent's (`agent/src/handlers/hostname.rs`) so a typo gets its message before the round trip; the agent checks again. Rules: trimmed, lowercased, one trailing dot dropped, at most 64 characters, not an IP address, and every dot-separated label matching `LABEL` (`^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$`). The agent answers the hostname it set and the `steps` it took, which the form shows. Agent errors lose their `invalid input: ` prefix.

## `src/server-actions/ipv6.ts`

IPv6 per domain: Settings > DNS & SSL > IPv6 and the IPv6 card on a domain's page. Every action returns its refusal instead of throwing it, because Next replaces a thrown message in a production build.

### `Ipv6Result`

Success carries `data`. Failure carries `error` and optional `unsupported`: true when the agent on this server has no IPv6 routes yet (an older version).

### `isUnsupported`

An agent older than this feature answers its routes with a bare 404 (status 404 with an empty body).

### `ipv6Error`, `failure`

`ipv6Error` gives the agent's message without its `conflict: ` / `invalid input: ` prefix. An unsupported agent gets "The agent on this server does not have the IPv6 settings yet. Update the panel, then try again."; a 404 with a body for a domain call means "<domain> has no DNS zone on this server." `failure` wraps it into an `Ipv6Result`, adding `unsupported: true` when it applies.

### `saveIpv6SettingsAction`

Settings > DNS & SSL > IPv6. Only the fields given are sent, so saving the default for new domains does not touch the address.

- `address`: `""` means automatic; anything else must be an IPv6 address ("Choose Automatic or one of the IPv6 addresses listed."). A new address moves the records of every domain with IPv6 on.
- `new_domains`: `"on"` or `"off"`, the default for new domains.
- Neither field given: "Nothing was changed."

Audit `ipv6.settings.set`, message `<what changed>; in effect: <address or none>`. Revalidates `/settings` and the `/domains` layout: the Add domain checkbox follows the new-domains default, and a new address moved the records shown on the domains' pages.

### `domainIpv6Action`

One domain's IPv6: state, records and checks. It is slow (DNS lookups), so the domain page asks for it after the page is up. Read only, nothing revalidated. Refuses a name that fails `isSafeDomain`.

### `setDomainIpv6Action`

Switches one domain's IPv6 on (publishes its AAAA records) or off (removes them) and returns the domain's state as the agent has it afterwards. Audit `dns.zones.ipv6` with `on, <address or "no address">` or `off`. Revalidates the domain page, `/domains` and `/settings`.

## `src/server-actions/mail.ts`

Mailboxes, forwarders, delivery tracking, the mail certificate, and which IP protocol outgoing mail uses.

### `createMailboxAction`

Email trimmed and lowercased; `quota_mb` defaults to 1024; a blank password lets the agent generate one (returned as `initial_password`). The domain must be one of `mailboxDomains()`; a subdomain of one gets "<domain> is a subdomain: create the mailbox on <parent> instead.", anything else "... is not a domain on this server. Add it on the Domains page first."

It auto-registers the domain as a mail domain when it is not one yet, because the agent's `create_mailbox` requires the domain to exist in `virtual_domains` (audit `mail.domains.create`). What the agent notes about the domain's mail records then comes back as `note`, also when creating the mailbox itself fails (added to the error). Agent refusals come back as the agent's sentence with `conflict: ` / `invalid input: ` stripped, e.g. "x@y.com already exists. Use Edit to change its password or quota."

### `updateMailboxAction`

- Only a quota the operator actually changed is sent and checked against usage: the form's `quota_mb` is compared with the hidden `current_quota_mb`. Both edit forms always submit the quota field, and the old browser minimum of usage + 1 blocked saving a new password for a full mailbox.
- Nothing to change: "nothing to change". Password at least 10 characters. Quota a positive number of MB, and at least current usage + 1 MB (read from `agent.mail.mailboxUsage`): "quota must be at least N MB (current usage is M MB)".
- Audit message is what changed: `password`, `quota` or `password+quota`. A set password is returned for display.

### `deleteMailboxAction`

Returns the agent's refusal instead of throwing it: Next replaces a thrown message in a production build, and the dialogs show what comes back here. The audit message records where the maildir went (`maildir moved to trash <id>`) and how many forwarders were removed. It revalidates `/mailboxes` on failure too, because the login may be gone even when its mail could not be moved to the trash.

### `createAliasAction`

Adds a forwarder: mail to `source` (an address, or `@domain` for the domain's catch-all) also goes to each destination. Destinations come one per line or comma separated (the split also accepts spaces and `;`). Returns how many were `added`.

### `deleteAliasAction`

Returns the agent's refusal for the Remove dialog: thrown, its message is replaced by Next in a production build. `label` is only used as the audit target.

### `trackDeliveryAction`

Track delivery: what Postfix did with mail to or from one address, over the last `days` (default 3).

### `ensureMailSslAction`

Makes sure a valid certificate covers `mail.<domain>`. The agent either re-issues the tenant's site certificate with the mail SAN or gets a standalone `mail.<domain>` certificate, then rewires the Postfix/Dovecot SNI maps. Returns the task id so the Domains page can follow it; `taskId` null means a certificate already covers it ("A valid certificate already covers this hostname.").

### Outgoing mail over IPv4 or IPv6

#### `MailIpWriteResult`, `MailIpReadResult`

A write the agent may refuse with 409 because the IPv6 side is not ready: `needsForce` asks the operator to confirm and send it again with force.

#### `IP_PROTOCOLS`, `IP_PREFERENCES`, `PREFERENCE_TEXT`

Allowed protocols `ipv4`, `ipv6`; allowed per-domain preferences `default`, `ipv4`, `ipv6`, with audit texts "server default", "IPv4 first", "IPv6 first".

#### `mailIpError`

The agent's message without its `conflict: ` / `invalid input: ` prefix. An agent older than this setting answers these routes with a bare 404 (no body): "The agent on this server does not have this setting yet. Update the panel, then try again." A 404 with a body for a domain call: "<domain> is not a mail domain on this server."

#### `setMailIpDefaultAction`

Server-wide: which protocol outgoing mail tries first. `force` is only true after the operator confirmed past the agent's 409. An unforced 409 means it was refused because IPv6 is not ready: nothing changed, the operator decides, so it returns `needsForce: true` without an audit row. A forced success is audited with "applied although IPv6 was not ready". Revalidates `/settings` and `/mailboxes`.

#### `setMailDomainIpAction`

One mail domain: follow the server default, or a protocol of its own. Same 409 / force handling as the server-wide default.

#### `mailIpCheckAction`, `mailDomainDnsCheckAction`

Live checks, slow because of DNS lookups: `mailIpCheckAction` checks both protocols server-wide (reverse DNS and so on); `mailDomainDnsCheckAction` checks one mail domain's DNS records for both protocols.

## `src/server-actions/mcpCommands.ts`

The approved command list on the MCP page (Commands tab). All admin-only; each change writes an `mcp.commands.update` audit row saying what was added, changed or removed, and revalidates `/ai-agent`. `add`, `edit` and `remove` work on the current list by the command's text, so two open tabs do not overwrite each other. At most 50 commands, no duplicates. A command that an app runs before its restart cannot be changed, removed or dropped by a reset until that app uses another one (`commandInUse`). `setCommandsLimitedAction` switches between Limited and No limit (audit `mcp.commands.limit`) and leaves the list as it is.

## `src/server-actions/mcpToken.ts`

MCP keys on the MCP page (`/ai-agent`, Keys tab). All admin-only; every change revalidates `/settings` and `/ai-agent` (`refresh`) and writes an audit row naming the key by id and name.

- `createMcpKeyAction(name, scope)`: trims and collapses spaces in the name, which must be 1-60 characters and unique (case-insensitive); at most 50 keys. Returns the token this one time. Audit `mcp.key.create`.
- `regenerateMcpKeyAction(id)`: new token for one key, returned once. Audit `mcp.key.rotate`.
- `updateMcpKeyAction(id, patch)`: any of `name`, `scope`, `disabledTools`. The tool list is de-duplicated, sorted, and refused if it names a tool the registry does not know. Audit `mcp.key.update` with the new scope and turned-off list when they were sent, and `renamed_from` on a rename.
- `deleteMcpKeyAction(id)`: removes the key; its clients get 401 at once. With no keys left, `MCP_TOKEN` applies if set, otherwise MCP is off. Audit `mcp.key.delete`.

## `src/server-actions/networks.ts`

Server networks: servers that join a network owned by one of them, exchange a roster signed by the owner and ping each other.

### `reachableSelf`

This server's address (`ownUrl()`), after checking that it answers there with its own key (`fetchIdentity(url).key === nodeIdentity().publicKey`): the other servers will use it. Errors: the `ownUrl` problem, "Other servers could not reach this one at <url>: ...", or "<url> is answered by another server, not this one; check where its DNS points".

### `saveNodeNameAction`

The name other servers see; the page saves it as the operator types. Stored in setting `networks.node_name`, validated by `cleanName(.., "Server name")`. Empty goes back to the host name.

### `createNetworkAction`

Creates a network owned by this server, with itself as the first member at the checked `reachableSelf` address.

### `usableInvite`, `InvitePreview`, `previewInviteAction`

`usableInvite` decodes a join code and refuses an expired one, one for a network this server owns, and one for a network it is already in. `previewInviteAction` shows what a join code leads to (name, owner URL, owner key fingerprint, expiry) before joining; nothing is sent yet.

### `joinNetworkAction`

Posts to the owner's `/api/peer/join` with the invite id, secret, this server's name and checked URL. Timeout 25 s (`timeoutMs: 25_000`), because the owner calls back this server's address before it answers. A `PeerError` with status 0 means the owner could not be reached. The answer's roster must apply (`applyRoster` with the owner's key) as `"applied"`, otherwise "the owner's answer did not add this server (<result>)". Success message: "Joined "<name>". The first pings arrive within 10 seconds."

### `createInviteAction`, `revokeInviteAction`

Owner only. The code carries network id, name, the owner's URL and key, invite id, secret and expiry; the audit records the invite id and expiry. `revokeInviteAction` silently does nothing for a non-owner.

### `removeMemberAction`

Owner only, and not this server itself ("delete the network instead"). After removing the member and publishing a new roster it pushes the roster to every other member and to the removed server too, so that server hears it and stops pinging.

### `leaveNetworkAction`

A member (not the owner) leaves: it tells the owner through `/api/peer/leave` (8 s timeout), then deletes the network locally whatever happened. When the owner could not be told, the result carries a message ("... so the owner shows this server offline until it removes it."); a message is only returned when there is more to say than the card disappearing.

### `deleteNetworkAction`

Owner only. Every member is told right away and drops the network when the signed final roster arrives. A member that cannot be reached now gets the same roster in answer to its next ping, because the owner keeps it (`dissolveNetwork` in `src/lib/networks/store.ts`). The member list is taken before `dissolveNetwork`.

## `src/server-actions/notifications.ts`

Notification channels (email, webhook, Telegram, agent webhook) stored in the panel's `notifications` table; the agent sends them.

### `EMAIL_RE`, `CHAT_ID_RE`, `BOT_TOKEN_RE`, `validTarget`

- `EMAIL_RE`: `^[^\s@,<>]+@[^\s@,<>]+\.[^\s@,<>]+$`.
- `CHAT_ID_RE`: a numeric Telegram user ID, negative for a group, 1 to 20 digits (`^-?\d{1,20}$`).
- `BOT_TOKEN_RE`: `<digits>:<key>`, the form @BotFather hands out, with a key of at least 20 characters from `[A-Za-z0-9_-]` (`^\d+:[A-Za-z0-9_-]{20,}$`).
- `validTarget`: email must match `EMAIL_RE`, Telegram must be a chat id ("the Telegram user ID is a number, like 123456789"), anything else (webhook) must be an `http:` or `https:` URL.

### `addNotificationAction`

Channel is `email`, `webhook`, `telegram` or `agent` (an agent webhook: https address and secret, checked by the agent's `/notifications/check` before it is saved); events are filtered to the ids in `NOTIFICATION_EVENTS` and stored comma separated. Telegram needs a bot token in `secret` ("the bot token looks like 123456789:AAH... (from @BotFather)").

`log_lines`: email is sent from this server, which keeps the logs anyway, so an email channel always gets the log lines of a failure (1). A webhook or a Telegram chat is somewhere else: log lines (which can hold email and IP addresses) go there only when the form's checkbox asked for them.

### `deleteNotificationAction`

Deletes the row; audited with the id.

### `testNotificationAction`

Posts to the agent's `/notifications/test` with the row's id, channel, target and secret. With the id, the agent reads the channel from panel.db as a real event does (its log-line choice included) and records the result on the row. A "chat not found" error gets the hint ". Open the bot in Telegram, press Start, then test again.": a bot can only message someone who has started a chat with it. `/notifications` is revalidated in `finally`, because the agent wrote the result on the row and the page shows it.

### `setLogLinesAction`

Whether a webhook or Telegram channel gets the log lines of a failure. Ignored for an email channel (always on) and a missing row.

### `setEmailFromAction`

Setting `notifications.email_from`: the mailbox notification email is sent as. Only an existing mailbox on this server is accepted (checked against `agent.mail.listMailboxes()`), so its domain's SPF and DKIM cover the message and bounces have somewhere to land. Unset, the agent falls back to Postfix's `root@<server hostname>`, but that is never offered.

## `src/server-actions/panelAccess.ts`

### `setPanelAccessAction`

Saves the panel access allowlist (IP addresses and CIDR ranges, split by `splitEntries`, each checked with `parseCidr`). The agent writes it into nginx (`agent.system.setPanelAccess`), so it applies to every request, the MCP endpoint included. A non-empty list that leaves out the address this request came from (`getClientIp`) is refused: saving it would lock the operator out on the next click. Only after the agent succeeded is the list stored in setting `PANEL_ACCESS_KEY` (comma separated). An empty list means open to every address.

## `src/server-actions/panelHost.ts`

The panel's own hostname setup (Settings).

### `validateHost`

Empty is allowed. Otherwise: no whitespace, at most 253 characters, must contain a dot (e.g. `panel.example.com`), must not be an IP literal (all digits and dots) because Postfix needs a real name, and only `[a-zA-Z0-9.-]`.

### `SetPanelHostOptions`

`createParentZone` and `issueSsl`, passed through to the agent.

### `setPanelHostAction`

Starts the panel-host setup task on the agent and returns its task id. The caller (`PanelHostForm`) streams progress through `/api/tasks/:id/stream` and calls `completePanelHostSetupAction` after the task succeeds. The value is trimmed and lowercased; the audit target is the host or `(empty)`.

### `completePanelHostSetupAction`

Called by `PanelHostForm` once the agent task fires `Done(succeeded)`. The agent has already created the PowerDNS zone or zones and, optionally, issued the certificate; this action backfills the panel SQLite `domains` table so the new hostname (and its parent, if one was created) show up under `/domains` as managed zones. `host` is the panel hostname the user just saved. The agent's current zone list is re-queried so no row is inserted for a zone that does not actually exist (e.g. if SSL succeeded but DNS creation had a race not visible from the SSE stream).

- Parent zone: if the agent created or used a parent zone, it is registered. The loop drops leading labels one at a time (`labels.slice(i)` for `i` from 1), so it checks the nearest ancestor first and takes the first one that is now a managed zone. (The old comment described this as walking labels right to left.)
- If there is no managed parent and the host itself became its own zone, the host is registered.
- An empty host is a no-op success. Audit message `inserted N domains row(s)`.

## `src/server-actions/postgres.ts`

PostgreSQL roles, databases, grants, pgvector and passwords, through the agent. It follows the same pattern as `databases.ts` (MariaDB).

### `PgOp`

The operation being translated: `create_role`, `create_database`, `update_database`, `drop_role`, `drop_database`, `grant`, `enable_pgvector`, `disable_pgvector`, `set_password`. `friendlyPgError` currently ignores it (`void op`).

### `unwrapAgentError`

Pulls the agent's body out of `agent <status>: <body>` and unwraps the agent's JSON envelope (`error` field; a non-JSON body is left as is), the same pattern as the MariaDB error mapper with only the engine-specific prefix different. The Postgres handler shells out to psql, so errors come back as psql's stderr embedded in the agent's `Subprocess` error variant; the boilerplate is stripped down to the meaningful part: ``subprocess `sudo` failed: ... stderr: ``, any other `subprocess ... failed: `, `invalid input: `, and `psql: error: `, then trimmed.

### `friendlyPgError`

Turns the most common Postgres error strings into one-line operator-friendly messages; covers the same ground as the MariaDB `friendlyDbError` (already exists, not found, dependency on other objects) and falls back to the unwrapped message.

- `role "x" already exists` / `does not exist`: "Role "x" already exists." / "Role "x" does not exist."
- `database "x" already exists` / `does not exist`: same form for databases.
- `is being accessed by other users`: hit when renaming a database that pgAdmin or an app still holds a connection to: "Can't rename - other clients are still connected to the database. Close pgAdmin query tools and any app connections to it, then retry."
- `role "x" cannot be dropped because some objects depend on it`: "Role "x" still owns objects in another database. Drop or reassign them first."
- `permission denied` (for a database or schema): "Permission denied - the postgres superuser may not have access to this object."
- pgvector package not installed on the server yet (CREATE EXTENSION cannot find `vector.control`: `could not open extension control file` or `extension "vector" is not available`): points the operator at the install card: "The pgvector package is not installed on this server yet. Install the "pgvector" card from the strip above first."
- `cannot drop extension ... because other objects depend on it` (DROP EXTENSION blocked because tables or indexes still use vector columns): "Can't disable pgvector - tables still use vector columns. Drop those columns first, then disable."

### `createPgRoleAction`

A blank password means "generate one" (returned as `initial_password`). A typed password is used exactly as typed: trimming it used to set a different password from the one the form showed. `superuser` checkbox; audited with message `superuser`.

### `createPgDatabaseAction`, `updatePgDatabaseAction`, `pgGrantAction`

Create with an optional owner; update renames (`new_name`) and/or changes the owner (audit `rename=<new> owner=<owner>`); grant defaults to `ALL PRIVILEGES`.

### `deletePgRoleAction`, `deletePgDatabaseAction`

Like the MariaDB ones, the delete actions return the refusal, because a thrown message does not survive a production build.

### `enablePgvectorAction`, `disablePgvectorAction`, `setPgRolePasswordAction`

Per-database pgvector extension switch; password set (an empty password lets the agent generate one, which is returned).

## `src/server-actions/privacy.ts`

Settings > Privacy. Every action returns its refusal instead of throwing it, because Next replaces a thrown message in a production build. The logic lives in `src/lib/privacy.ts`.

### `PrivacyPruned`, `PrivacySaveResult`

`PrivacyPruned`: how many rows of the panel's own tables the new retention deleted (`audit`, `logins`, `tasks`). `PrivacySaveResult` failure fields: `saved` means the setting is stored and only applying it on the server failed; `needsConfirm` means saving deletes data, so the operator has to confirm first.

### `applyAfterSave`

The settings are stored first; the agent then brings the system to them (`applyPrivacy`). A failed apply answers `saved: true` with "Saved, but not applied: <reason>. Save again to retry."

### `savePrivacyLogsAction`

Website logs: visitor addresses full or masked (`log_ip`), query strings kept or left out (`log_query`).

### `savePrivacyRetentionAction`

"Keep logs for N days"; an empty `days` means no limit. A value that deletes data the current one keeps (`retentionIsLower`) is only saved with `confirmed`, which the form sends after the operator said yes; otherwise it answers `needsConfirm` with "This deletes logs older than N days. Confirm to save it." The panel's own tables are pruned right away (`pruneByRetention`), not at the next daily run, and the counts come back as `pruned`.

### `savePrivacyLookupsAction`

Outside lookups: the server locations on My Networks (`server_geo`). Panel only, no agent call. Revalidates `/settings` and `/networks`.

### `privacyStatusAction`

What holds on the server now (the "Check again" button).

### `subjectSearchAction`

Personal data request: what the server and the panel hold about one email address or IP address. The value comes in the action's POST body, never in a URL, and the audit entry holds a hash of it.

### `subjectEraseAction`

Erases the subject from the listed sources; see `eraseSubject` in `src/lib/privacy.ts`.

## `src/server-actions/quickInstall.ts`

Quick-install recipes (Docker containers set up by the agent: Roundcube, n8n, phpMyAdmin, ...) and their settings. Every write returns a task id the card streams.

### `N8N_AUTO_CHECK_KEY`

Per-recipe page-load update probes. The apps-wide toggle (`apps.auto_check_updates`) only covers panel-managed Git apps; each quick-install app with a registry probe gets its own key, so the operator pays for exactly the checks they want. Only n8n has a probe today (`"quickinstall.n8n.auto_check_updates"`); when another recipe grows one, give it its own key next to this one.

### `getN8nAutoCheck`, `setN8nAutoCheckAction`

Whether `/apps` asks Docker Hub for a newer `n8nio/n8n` image on each load. Until the operator flips n8n's own switch (no row yet, the setting reads `""`), it inherits the apps-wide toggle `apps.auto_check_updates` (see `src/server-actions/apps.ts`): before the per-app split that toggle gated this probe too, so an operator who had opted out of page-load checks must stay opted out, and not get the registry call (capped at 6 s) silently re-enabled by a deploy. The setter audits `quick-install.n8n_auto_check`.

### `quickInstallAction`

Runs a recipe by `slug` and returns the task id and slug.

### `getRoundcubeSettingsAction`

Reads the current Roundcube container environment (mail host, IMAP and SMTP ports) so the UI can show them as editable fields. Wrapped as a result so the client can show "Roundcube isn't installed yet" gracefully instead of throwing.

### `updateRoundcubeSettingsAction`

Applies edited Roundcube settings: tears down and recreates the container with the new IMAP/SMTP target. The agent task wipes the cached `config.inc.php` in the `roundcube_config` volume so the new values actually take effect (the Docker image's entrypoint only generates the config on first run). User preferences in `roundcube_db` are preserved. Checks: mail host required and an FQDN (contains a dot); ports 1..65535, defaults IMAP 993 and SMTP 587.

### `getN8nSettingsAction`

Reads the current n8n container environment (`host`, `protocol`, `webhook_url`) and the domain suggestions the agent extracted from `/domains`. Wrapped as a result so the client can render "n8n not installed yet" gracefully.

### `updateN8nSettingsAction`

Applies edited n8n public-URL settings. Recreates the container with the new environment variables; the `n8n_data` volume (workflows, credentials, SQLite database) is left untouched so the operator loses nothing. Checks: host is an FQDN, protocol `http` or `https`, webhook URL starts with `http://` or `https://`.

### `updateN8nAction`

Pulls the latest `n8nio/n8n` image and recreates the container on it. Preserves the operator's public-URL environment, the port bind and the `n8n_data` volume (workflows, credentials, SQLite database). Returns a task id so the card can stream the docker update log. Shaped for `useActionState` (`_prev`, `_fd`) so `N8nUpdateButton` can dispatch it like the other card actions.

### `getPhpMyAdminSettingsAction`

Reads the phpMyAdmin container's current `PMA_ABSOLUTE_URI` and the suggested domains from `/domains` (port-mode sites mapped to port 8081). Wrapped as a result so the UI can render "phpMyAdmin not installed yet" gracefully instead of throwing.

### `updatePhpMyAdminSettingsAction`

Applies an edited `PMA_ABSOLUTE_URI`: recreates the container with the new environment so its cookie-secure detection picks it up. Preserves the current bind. No persistent state is touched: phpMyAdmin has no data volume in this recipe, every login is independent. An empty value is allowed and means "clear the variable" (back to the default); a non-empty value must start with `http://` or `https://`, and the agent validates again. Revalidates `/databases` and `/apps`.

### `setBindAction`

Rebinds a recipe's published port to `127.0.0.1` (behind nginx only) or `0.0.0.0` (all interfaces); nothing else is accepted.

## `src/server-actions/redirects.ts`

URL redirect rules per domain, stored in the panel's `redirects` table and pushed to nginx by the agent (`syncDomainRedirects` in `src/lib/redirects.ts`).

### `parseFields`

`match_mode` `exact` or `prefix` (default `exact`), `code` 301 or 302 (default 301), the source path normalized for the match mode and validated, the target URL validated.

### `isUniqueViolation`, `duplicateMessage`

A SQLite `SQLITE_CONSTRAINT*` error code means the (domain, source path, match mode) rule already exists: "<domain> already has an exact|a prefix redirect for <path>."

### `createRedirectAction`, `updateRedirectAction`

Every mutation is "write the row, then push the domain's whole rule set to the agent". If the agent refuses (bad rule, no vhost, `nginx -t` failed), the row is rolled back (the inserted row deleted, or the update reverted to the previous values) so the page never shows a rule nginx is not serving. Audit message `<code> <match_mode> -> <target>`.

### `deleteRedirectAction`

Returns the agent's refusal for the delete dialog: thrown, its message is replaced by Next in a production build. A row that no longer exists is a success. The row is deleted first, then the rules are synced; on a sync failure the row is re-inserted with its original id and `created_at`. Exception: a 409 means the domain has no panel-managed vhost any more (its site or app was removed). Nothing on disk is serving the rule, so dropping the row is the right outcome; it carries on instead of resurrecting a dead rule.

## `src/server-actions/serverSnapshots.ts`

Whole-server snapshots: export, one-time pull links, pull on a new server, import, discard and delete. Agent errors are shown without their `conflict: ` / `invalid input: ` prefix (`plain`).

### `estimateSnapshotAction`

What a snapshot would hold and whether it fits on the disk, with or without the Drive.

### `createSnapshotAction`

Starts the export. The passphrase (checked by `passphraseProblem`) goes to the agent in the request body and nowhere else: not into the audit row (not even hashed), a URL, the database or a log. Audit target `with Drive` / `without Drive`. `pauseDocker` is passed through to the agent.

### `LinkResult`, `createLinkAction`

A one-time link another server pulls snapshot `name` with. The link is returned once; only a hash of its secret is kept. Checks: the name matches `SNAPSHOT_NAME`, `ttlHours` is one of `LINK_TTLS_HOURS`, and the snapshot is listed by the agent with `location === "local"` (made on this server). The result may carry a `warning` from `createLink`. Audit `link <id>, <ttl> h`.

### `revokeLinkAction`

Checks the id against `LINK_ID` and that the link exists, then revokes it.

### `pullSnapshotAction`

On the NEW server: fetches a snapshot from the old one's link. The link is `https://<panel>/api/snapshot-pull/<id>#<secret>`; the secret (the URL fragment) goes to the agent apart from the address and is not audited (the audit target is only the host). Checks: `http:` or `https:`, path `/api/snapshot-pull/` plus a 22-character `[A-Za-z0-9_-]` id, no query string, and a 43-character `[A-Za-z0-9_-]` secret ("The link is missing its secret (the part after #). Copy the whole link.").

### `preflightImportAction`

Opens a snapshot with its passphrase and says what it holds and whether this panel can import it. Changes nothing.

### `startImportAction`

Imports a snapshot: this server takes over everything the old one hosted, its panel logins included. The passphrase goes to the agent only. `replacesOld` is audited as "replaces the old server".

### `discardImportAction`

Undoes an import that stopped part way; the import's journal says what it did.

### `deleteSnapshotAction`

After the agent deleted the file, every link for it is revoked (`revokeLinksFor`): a link for a file that is gone must not work for a new file that gets the same name.

## `src/server-actions/services.ts`

### `serviceActionExec`

Runs a systemd action on a unit through the agent (`agent.services.action`, which whitelists the actions). Returns the agent's refusal: thrown, its message is replaced by Next in a production build and the operator gets the page's error screen. `/services` is revalidated on failure too, because a refused restart can still leave the unit in another state. Audit action `services.<action>`.

## `src/server-actions/settings.ts`

Generic and dedicated setting writes for the Settings page. All of them upsert into the `settings` table.

### `PLAIN_SETTING_KEYS`, `setSettingAction`

The settings the forms save through `setSettingAction`: `dns.ns_pair`, `panel.ip_allowlist`, `panel.session_ttl_minutes`. Every other key has an action of its own that checks the value (the panel access list, the timezone, the upload limit, the MCP token, ...); taken here, it used to be written without those checks, so any other key is refused with "This setting cannot be changed here."

- `dns.ns_pair`: two nameservers or none, through `nsPairValue`; more than two is refused ("Two nameservers at most."). The agent ignores anything else and quietly falls back to the per-zone defaults, so it is checked here.
- `panel.ip_allowlist`: the agent splits this list on commas and writes each entry into fail2ban's `ignoreip` as is (`sync_operator_ignoreip` in the agent's `firewall.rs`), so every entry has to be an IP address or a CIDR range (`parseCidr`). The form checks that too, but the action can be called without the form. The bad entry is quoted cut to 80 characters; the stored value is the entries joined with `, `.
- After saving `panel.ip_allowlist`, the trusted IPs are mirrored into fail2ban's dovecot `ignoreip` (`agent.firewall.syncOperatorIgnoreip()`) so a misconfigured mail client cannot get the office banned. The agent reads the setting back from panel.db itself; the call only signals that it changed. The value stays saved either way, but a failed sync is reported ("Saved, but fail2ban was not updated: ... Save again to retry.") instead of showing "Saved." while fail2ban still bans those IPs.

### `setPanelTimezoneAction`

A dedicated action for `panel.timezone` because it needs IANA time zone validation: a bad value would crash every page that formats a time. Same backing store as `setSettingAction`, with a check up front: `new Intl.DateTimeFormat("en", { timeZone })` throws `RangeError` when the runtime does not recognize the name ("Use an IANA name like "Europe/Berlin", "America/New_York", or "UTC"."). The Topbar and the audit page both read it on render, so it revalidates the root layout (`revalidatePath("/", "layout")`) and the new time zone shows everywhere without a hard refresh.

### `setUploadLimitAction`

A dedicated action for the upload limit: a whole number of MB from 1 to `UPLOAD_LIMIT_MAX_MB` that the agent and nginx behind the upload route can take (see `src/lib/uploadLimit.ts`). Stored under `UPLOAD_LIMIT_KEY`.

### `setTabTitleAction`

Settings > Appearance: the panel's name in browser tabs (`src/lib/tabTitle.ts`, validated by `tabTitleValue`). Empty puts the default back (audit message `(default)`). Revalidates the root layout, because every page's `<title>` comes from it.

## `src/server-actions/setup.ts`

The first-run setup wizard.

- Keys: `panel.setup_complete` (`COMPLETE_KEY`, `"true"` when done), `panel.setup_step` (`STEP_KEY`, one of `SETUP_STEPS` from `src/app/(setup)/setup/steps`; an unknown stored value falls back to the first step), `security.fail2ban_policy` (`POLICY_KEY`, JSON).
- `getSetupState`: reads complete and step (`requireSession()` first).
- `advanceSetupStepAction(next)`: refuses an unknown step.
- `setFail2banPolicyAction`: `bantime` and `findtime` are a positive integer with an optional `s`/`m`/`h`/`d`/`w` suffix, `maxretry` 1..1000, at least one jail. The agent applies the policy first; only then is it stored as JSON. It revalidates `/setup` and also `/firewall`, because the firewall page has its own policy form using this same action.
- `getFail2banPolicy` (`requireSession()` first): defaults when unset: `bantime` `1h`, `findtime` `10m`, `maxretry` 5, jails `sshd`, `postfix-sasl`, `dovecot`. When the stored JSON does not parse, the fallback jails are only `sshd`; a missing jails array reads as empty.
- `triggerAptUpgradeAction`: starts the agent's apt upgrade task and returns its id.
- `completeSetupAction`: sets complete and redirects to `/dashboard`.

## `src/server-actions/sites.ts`

Websites (nginx vhosts on the agent, mirrored in the panel's `sites` table): the Add domain form (create, replace, adopt), route changes, delete, and SSL issue, renew and retry. DNS zone helpers come from `src/server-actions/_dns_ensure.ts`.

### `ActionResult`

Success may carry `taskId` (an SSL order to follow) and `warnings` (DNS or mail setup that failed while the site itself was created). A failure with `conflict: "agent_only"` and `domain` means the vhost already exists on the server but not in the panel, so the form offers Replace and Adopt.

### `FQDN_RE`, `FOLDER_RE`

`FQDN_RE`: lowercase labels of 1 to 63 characters (letters, digits, inner hyphens), at least two labels. `FOLDER_RE`: an absolute path of `[A-Za-z0-9._/-]`.

### `resolveRoute`

Turns the form's mode into a route.

- `port`: 1..65535. Port 10000 is refused (the panel itself). Ports 80 and 443 are refused, mirroring the agent's `build_route` in the same words: nginx listens on 80 and 443, so such a site would proxy to itself ("... use the port the app listens on").
- `folder`: defaults to `/var/www/<domain>`; must match `FOLDER_RE`, contain no `..` segment and be at most 256 characters. Then it mirrors the agent's `is_safe_folder_path`: the folder is chowned to `www-data`, so only a folder of its own under `/var/www/` or `/srv/drive/` is allowed (a path directly naming one of those roots is not), and nothing under `/var/www/vps-panel-acme` (the ACME challenge folder) or `/srv/drive/restores` (restored backups).
- `dns_only`: no vhost.

### `ParsedForm`, `parseAndValidate`

Reads the Add domain form. `ipv6` is IPv6 for a new zone; undefined means the server default. It is sent only when the form offered the choice (a new zone, and an agent that has IPv6 settings): `"on"` is true, `"off"` false, absent undefined, and then the agent applies its default. Force www is refused on a `www.` name. For a subdomain (`isSubdomainName`) Force www and mail setup are switched off.

### `boundAppFor`, `checkAppSubdomainCollision`

`boundAppFor`: the name of the panel app bound to this routing slot (`apps.subdomain = domain`), if any. `checkAppSubdomainCollision` refuses a site on a name an app uses ("domain is in use by app ...").

### `doCreate`

Creates the vhost on the agent (with `replace` for Replace) and inserts the `sites` row, in one transaction with the removal of the old row for Replace (`ssl_requested` from `issueSsl`, `ssl_issued_at` and `last_ssl_error` NULL).

- No UFW rule is opened for a port-mode site's upstream: nginx reaches it on 127.0.0.1, which UFW does not filter. Opening the port (as this used to) only made the app reachable on `<ip>:<port>`, past nginx and HTTPS.
- With SSL requested and a task id, `pollSslTaskAndReconcile` runs fire-and-forget: it polls the agent's task until it settles so the `/domains` row flips out of "issuing..." to either a real certificate badge or a Retry button with the actual failure reason.
- On failure, Replace and Adopt are only offered when the vhost is already on the server: a 409 whose body contains `site for <domain> already exists` returns `conflict: "agent_only"`. The agent refuses with 409 for other reasons too (`www.<d>` next to `<d>` with Force www, say): those must show the agent's reason, and Replace would only run into the same refusal.
- Revalidates `/domains` and `/firewall`.

### `ensureMailDomain`

Like `ensureDnsZone`: never throws, returns a sentence ("Mail for <domain> was not set up: ...") when mail setup failed, or the agent's note when it left existing records alone ("Mail for <domain>: ..."). Audit message includes the agent's note and the mail SSL task id.

### `createSiteAction`

Order matters:

1. The panel's own hostname (`config.panelHost`) is refused: it is served by the panel, and a site with that name would be loaded first by nginx and hide the panel.
2. App collision check.
3. The "site already exists" check (except for `dns_only`) runs before the DNS zone and the mail domain are set up, so a refused request has not created them on the way.
4. DNS zone (`ensureDnsZone` with the `ipv6` choice), when asked; a failure becomes a warning.
5. Mail BEFORE the site. The site's SSL task builds its SAN list from the agent's view of mail tenants, so the tenant row has to exist by then for the certificate to carry `mail.<domain>`. When the site issues SSL itself, the agent is told not to order a separate mail certificate (the site certificate covers it); a DNS-only or no-SSL site gets a standalone `mail.<domain>` certificate.
6. The site (`doCreate`, audit `sites.create`), unless `dns_only`. Warnings are attached to a successful result.

### `SiteWwwFacts`

What `GET /sites/<d>/status` reports about the www name besides the certificate. An agent from before the www clash refusals leaves both fields out, and such an agent does not refuse the create either.

- `www_served_by`: the vhost file, other than the ones the delete removes, that serves `www.<d>`.
- `force_www_parent`: for `www.<d>`: `<d>`, when its vhost answers `www.<d>` through Force www.

### `wwwClashBeforeReplace`

The reason a replace of `domain` cannot work, or null. Asked with a status read, which changes nothing. If the status read fails, the replace does not start ("could not check <d> on the server before replacing it, so nothing was changed: ..."). With Force www on and `www_served_by` set: `www.<d>` is served by its own vhost, so nginx would ignore Force www on `<d>`; remove the `www.<d>` site first or replace with Force www off. With `force_www_parent` set: the parent already serves this name through Force www; turn Force www off on the parent first.

### `replaceSiteAction`

Replace an existing vhost (the `agent_only` conflict). Not for `dns_only`.

1. App collision check.
2. `wwwClashBeforeReplace`, so a www clash is explained before anything starts.
3. `doCreate` with audit `sites.replace` and `replace: true`: one step on the agent, which writes the new vhost over the old one and puts the old one back when nginx refuses it. Redirects, custom directives and DNS records stay.

### `adoptSiteAction`

Registers an existing vhost in the panel; not for `dns_only`, not when a row exists or an app uses the name. Adopt starts no issuance. Marking SSL requested without a certificate used to leave the row on "issuing..." forever, so `ssl_requested` follows the certificate that is really there (from `agent.sites.status`: the certificate exists and `days_remaining >= 0`), and `ssl_issued_at` is set to now only then. Install SSL covers the rest. A UNIQUE/constraint error answers "site already exists".

### `siteFormDispatchAction`

Routes the Add domain form by its `intent` field: `replace`, `adopt`, or (default) `create`.

### Button actions

The actions below that a button runs directly (Delete, Remove, Renew, Retry, Install SSL) return a failure as `{ ok: false, error }`. Thrown, the message is replaced by Next in a production build and the operator gets the page's error screen instead of the agent's reason.

### `removeAgentOnlySiteAction`

Deletes a vhost that exists only on the agent (no panel row). A warning from the agent goes to `/domains?warning=...`, as in `deleteSiteAction`.

### `deleteSiteAction`

Removing a bound slot would leave the app's unit listening for a vhost that no longer exists, so a name bound to an app redirects to `/domains?error=...` ("... remove the domain on /apps/<app> first."). After the agent deleted the site, the `sites` row and the domain's `redirects` rows are deleted: the agent already dropped the vhost and its redirects include, and this mirrors that in panel.db so `/redirects` does not show rules nothing serves.

### `updateSiteRouteAction`

Changes an existing site's mode, port, folder, Force www and SSL. Cannot change to `dns_only`. For a name bound to an app, the mode must stay `port`. A new port goes through `changeAppPort` (`src/lib/appPort.ts`) first, which moves the app and the vhost together; the rest of the form (SSL, Force www) is then saved as for any site. If that last step fails after the port changed, the error says that the port did change. Returns `RouteUpdateResult`: `message`, `warning` and `log` come from the port change. After the agent accepted, the `sites` row is updated. When the agent started an SSL task, `last_ssl_error` is cleared and the task is followed with `pollSslTaskAndReconcile` like create does, so the row flips to valid or to "failed + Retry" instead of "issuing..." forever.

### `saveNginxCustomAction`

Saves the custom nginx directives of a domain through the agent (`agent.nginxCustom.put`), which tests them with `nginx -t` and keeps the old config when nginx refuses. Admin only; more than 32 KB is refused before the agent call. Audited as `sites.set_nginx_custom` with the text as the request, ok or error. The agent's message is passed through without its `invalid input: ` / `conflict: ` prefix. Revalidates the domain page and the app pages (the card is on both). Returns the stored text as `data.directives`.

### `renewSslAction`

Renews through the agent and clears `last_ssl_error`.

### `renewSslTaskAction`

Renew for the Domains list: the same agent call as `renewSslAction`, but it hands the task id back so `<SslTaskButton>` can follow the order and refresh the row when the new certificate lands, instead of the operator reloading blind.

### `retrySslAction`

Re-sends the site's stored route to the agent with `issue_ssl: true`, sets `ssl_requested = 1` and clears `last_ssl_error`, and follows the task. On failure it stores the message in `last_ssl_error` and still returns ok: a refused retry is on the row already (`last_ssl_error`, the "failed" badge).

### `installSslAction`

One-click "Install SSL" for a DNS-only row (an apex zone, or an A record of a subdomain in a managed parent). Creates a default static-folder site at `/var/www/<domain>` with `issue_ssl=true` (after `ensureDnsZone`); the agent starts the SSL task and `pollSslTaskAndReconcile` sets `ssl_issued_at` / `last_ssl_error` once it settles. `force_www_redirect` is false on purpose, so an apex install does not pre-claim the `www.` sibling; an operator who wants www in the SAN list uses the full Add domain form. An `agent_only` conflict answers "Domain already has an nginx vhost on the agent; use the Add domain form to Adopt or Replace."

## `src/server-actions/ssh.ts`

The SSH server configuration, authorized keys, generated keypairs and the raw `authorized_keys` / `~/.ssh/config` files of a Linux user.

### `isKnownSystemUser`

A defense-in-depth check that `name` is a real Linux account before the agent is asked to write SSH key files for it. The agent is the actual security boundary (it resolves the home directory with `getpwnam` and rejects unknown users), but validating here gives the operator an immediate, clear error instead of a raw "agent 400: no such user", and stops a tampered form POST (the user field is a dropdown, but dropdowns are trivially editable) from reaching the socket with a bogus name. If the user list cannot be fetched (agent or socket down), it answers `true` rather than hard-blocking: the same outage would fail the following write anyway, and that real error is better than a misleading "no such user". It is a convenience gate, not the trust boundary. An empty name is false.

### `ROOT_LOGIN_MODES`

`yes`, `prohibit-password`, `forced-commands-only`, `no` (sshd `PermitRootLogin`).

### `SshConfigResult`, `setSshServerConfigAction`

The SSH server form's result. `needsForce`: the agent refused a change that would leave no way to log in (password login off while nobody has a key); the operator may confirm and send it again with force.

- Only fields that differ from the live values (the form's hidden `current_*` inputs) are sent. The form used to send everything, so saving a new port also rewrote the root-login mode it had displayed wrongly. Nothing different: "Nothing changed."
- `port` 1..65535; `idle_timeout_minutes` 0..1440; `permit_root_login` one of `ROOT_LOGIN_MODES`.
- `password_auth`: an unchecked checkbox is not submitted at all, so "off" is its absence; it is compared with `current_password_auth` (`"1"` = on).
- `force=1` is only sent by the form's confirmation button, after the agent refused the same change. A forced success is audited with "applied after confirming the agent's warning".
- A 409 on an unforced change that touches `password_auth` or `permit_root_login` means it was refused because nobody could log in afterwards: nothing changed, the operator decides, so it answers `needsForce` without an audit row. A 409 for a port another service holds (`already in use`) is not something force can fix, so it stays a plain error.
- Revalidates `/settings`, `/users` and `/setup`.

### `addSshKeyAction`

Checks the user with `isKnownSystemUser` ("no such Linux user: ..."), then adds the key with an optional label.

### `removeSshKeyAction`

A removal after which nobody could log in over SSH comes back with `needsForce` (`isLockoutWarning`); the second try passes `force`. Returns the agent's refusal: thrown, its message is replaced by Next in a production build and the delete dialog used to show a generic text. `purgeKeypair` (a keypair name) also deletes the keypair files: audit message "purged keypair files ~/.ssh/<name> (+ .pub, config Host block)".

### `fetchSshPublicKeyAction`

Reads a public key by fingerprint; audited as `ssh.keys.view_public`.

### `fetchSshPrivateKeyAction`

Private-key reads are audit-logged (`ssh.keys.view_private`, success and failure) as a sensitive action: the operator is exporting key material through the panel, which is the closest thing the system has to a "credential reveal" event.

### `updateSshPublicKeyAction`, `updateSshPrivateKeyAction`

Rewrite a key; the public-key update returns the new fingerprint (audit `new_fp=...`) and can answer `needsForce` like a removal.

### `fetchSshFile`, `saveSshFile` and their four wrappers

Read or overwrite a user's `authorized_keys` or `~/.ssh/config` whole. The read returns `seen`, which the save hands back: the agent refuses when the file changed meanwhile, and `force` does not override that. A save of `authorized_keys` can answer `needsForce` like a key removal. A save is audited `ssh.files.<which>.write` with the byte count only, and revalidates `/ssh-keys` because the key table on that page is read from these files. Wrappers: `fetchAuthorizedKeysFileAction`, `saveAuthorizedKeysFileAction`, `fetchSshConfigFileAction`, `saveSshConfigFileAction`.

### `KEYPAIR_NAME_RE`, `generateSshKeypairAction`

Generates an ed25519 keypair on the server, appends the `.pub` to `authorized_keys` (so the same keypair also works for inbound SSH), and registers a Host alias in `~/.ssh/config` pointing at github.com. Typical use: lets the panel itself `git clone` from a private GitHub repo without the operator running `ssh-keygen` by hand. The name is lowercased and must match `^[a-z0-9][a-z0-9_-]{0,30}[a-z0-9]$` (2 to 32 characters); the user must pass `isKnownSystemUser`.

## `src/server-actions/swap.ts`

### `wholeNumber`

Reads a form field as a whole number of at most 6 digits, else null. A missing field must never read as 0, which would turn swap off.

### `setSwapAction`

Starts the agent's swap task (create, resize or remove `/swapfile`, and set `vm.swappiness`) and returns its id. The form streams the task log and refreshes the page when the task ends, so nothing is revalidated here. `size_mb` is required ("Pick a swap file size."). `swappiness` is 0..200: kernels since 5.8 take up to 200 (meant for zram), and the form offers the live value, so that value has to save. The agent's refusals are sentences once their error-kind prefix (`conflict: ` / `invalid input: `) is off. Audit target is the JSON of size and swappiness.

## `src/server-actions/tailscale.ts`

Tailscale on the server, through the agent.

### `NAME`

The name on the tailnet: `^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$`, mirroring `check_hostname` in `agent/src/handlers/tailscale.rs` (letters, digits and hyphens, no dots or spaces, 63 characters at most). Empty means the server's hostname.

### `admin`

The admin session, or null (answered with "Only admins can manage Tailscale."). Every action here is admin-only, reads included: the status carries the login link, and whoever opens it can put this server in their own tailnet.

### `cleanOptions`, `describe`

`cleanOptions` validates the name and coerces the switches `ssh`, `accept_routes`, `accept_dns`, `exit_node` to strict booleans. `describe` is the audit message (`name=... ssh=... exit_node=... accept_routes=... accept_dns=...`).

### `getTailscaleStatusAction`

Status, admin only (see `admin`).

### `tailscaleLoginAction`

Starts `tailscale up` (agent task `tailscale:up`): with a login link someone opens within 15 minutes, or with an auth key. The key is never logged; the audit target is only `auth key` or `login link`.

### `saveTailscaleSettingsAction`

`tailscale set` on a logged-in server. Settings the panel does not show (routes added by hand, tags) stay as they are. Returns the steps taken.

### `simple`, `tailscaleConnectAction`, `tailscaleDisconnectAction`, `tailscaleLogoutAction`

- Connect: starts `tailscaled` if it is stopped, and brings a disconnected server back up with its settings unchanged.
- Disconnect: `tailscale down`, off the tailnet but still logged in.
- Logout: `tailscale logout`, which also cancels a login still waiting.

All revalidate `/apps` and audit `tailscale.<kind>`.

## `src/server-actions/terminal.ts`

Actions behind `/terminal`. Command EXECUTION is not here: it streams through `/api/terminal/exec`, because a server action's result is serialized and could not deliver output line by line while the command is still running. These cover the folder tree and the per-folder command history around it (`src/lib/terminalHistory.ts`). All admin-only; history is per user.

### `toRel`

Absolute path to the `fs` root's relative form (`/` becomes `""`).

### `listDirsAction`

Subdirectories of `absolute`, for one level of the tree (directories and symlinks to directories). The tree loads lazily: expanding a node fetches only its children, so opening `/terminal` does not walk the entire filesystem.

### `historyAction`, `deleteHistoryAction`, `clearHistoryAction`, `recentPathsAction`

Read, delete one entry, clear one folder's history, and the recently used folders. The mutating ones return the folder's fresh history.

### `recordCommandAction`

Called by the client after a command is dispatched. Kept separate from the exec route so a command that fails, or that the operator stops halfway, is still remembered: the one that went wrong is usually the one to recall.

## `src/server-actions/theme.ts`

The panel theme (setting `panel.theme`, `THEME_SETTING_KEY`) and the saved-theme library (setting `panel.themes`, `THEME_LIBRARY_SETTING_KEY`). Logic in `src/lib/theme.ts` and `src/lib/accent.ts`.

### `setThemeAction`

Persists the active panel theme. It stores the CONFIG (the accent, the three dials vividness, tint and glow, and any hand-pinned shades in `overrides`), never the derived palette, so the palette cannot go stale against a change in `deriveTheme`, and a shade the operator did not pin keeps tracking the accent.

`parseThemeConfig` is the gate, and it is total: it drops unknown keys, clamps the dials to 0..1, and runs every colour through `normalizeHex` so nothing but `#rrggbb` survives. That matters because these values end up inside an inline `style` attribute on every page. Re-serializing the PARSED config (`serializeThemeConfig(cfg)`), rather than storing the submitted string, is what guarantees only clean data reaches the database. Audit message `<accent> v<vividness> t<tint> g<glow>` plus `+N pinned`.

The palette is injected by the ROOT layout, so every route in every route group renders it: it revalidates the whole tree (`revalidatePath("/", "layout")`), the way the timezone change does.

### Saved-theme library

Independent of the ACTIVE theme in `panel.theme`: saving a theme into the library does not apply it, and applying one does not touch the library. The root layout never reads the library at all. `writeLibrary` stores the list with `serializeThemeLibrary`. All library actions revalidate `/settings` only and audit as `settings.set` on the library key.

#### `nameTaken`

Case-insensitive, so "Dragon" and "dragon" cannot both sit in the grid. `exceptId` skips the theme being renamed.

#### `saveThemeAsAction`

Saves the submitted config (through `parseThemeConfig`) into the library under a new name (`normalizeThemeName`; empty refused) and a new `randomUUID()` id. At most `MAX_SAVED_THEMES` themes ("... delete one first"); a taken name is refused.

#### `updateSavedThemeAction`

Points a saved theme at a different config, keeping its name and id.

#### `renameSavedThemeAction`

Renames, refusing an empty or taken name.

#### `deleteSavedThemeAction`

Removes a saved theme (a missing one is a success). It deliberately does NOT touch `panel.theme`: if the operator is currently running this theme, deleting the bookmark should not repaint their panel out from under them.

## `src/server-actions/update.ts`

The panel's self-update.

- `checkUpdateAction`: session-level read of `agent.system.updateCheck()`.
- `triggerUpdateAction`: starts the agent's self-update task and returns its id. A refusal comes back without its `conflict: ` prefix, e.g. "wait for the running tasks to finish before updating the panel: apps.update:x".
- `setPanelAutoUpdateAction(enabled)`: admin only. Writes `panel.auto_update` as `"1"` or `"0"` (the agent's daily `auto_update_loop` reads it; no row means on), audits `settings.set` with "on"/"off", revalidates `/settings`.

## `src/server-actions/users.ts`

Panel logins (the `users` table) and Linux accounts (through the agent) on `/users`. These actions use `requireSession()` and then check `s.role === "admin"` themselves, answering "admin role required" (root password: "forbidden: admin role required") instead of redirecting.

### `UNIX_NAME_RE`

Linux account names: useradd's default `NAME_REGEX`, `^[a-z_][a-z0-9_-]{0,31}$` (start with a-z or `_`, then a-z, 0-9, `_` or `-`, at most 32 characters). Kept in lockstep with the same constant in `is_safe_unix_name` in `agent/src/handlers/system.rs`, so the panel can reject obvious bad input before the round trip to the socket.

### `PanelUserRow`, `EMAIL_RE`, `VALID_ROLES`

Panel roles are `admin` and `user`. `EMAIL_RE`: `^[^@\s]+@[^@\s]+\.[^@\s]+$`.

### Panel logins

#### `listPanelUsers`

Read helper: every panel-login user, ordered by id, for the `/users` page server component. `async` only to satisfy `"use server"`; the SQLite read itself is synchronous.

#### `createPanelUserAction`

Admin-only: non-admins must not be able to grant access to the panel. On success the new user can sign in at once. Checks: email valid, at most 254 characters, not taken; password at least 12 characters, equal to the confirmation, no newlines; role `admin` (the default) or `user`. Audit message `role=<role>`.

#### `resetPanelUserPasswordAction`

Admin reset of another panel user's password. Revokes all live sessions of that user so their next request bounces them to `/login` (forcing a re-login on every device), so a stale session cannot outlive the password change. The current user cannot reset their OWN password here ("use /settings to change your own password (requires current pw)"): `/settings` change password requires the existing password as a defense-in-depth check. Same password rules as create.

#### `deletePanelUserAction`

Self-protection ("cannot delete yourself") plus a last-admin guard ("cannot delete the last admin"), so the operator cannot lock themselves out of the panel by removing the only account that can log in. The deleted user's sessions are explicitly marked revoked first, so any open browser tab is bounced on its next request, even if the `DELETE FROM sessions` that follows cascades silently. A refusal is returned, not thrown: Next replaces a thrown message in a production build, and the dialog promises the reason.

#### `setRootPasswordAction`

Resets the OS-level `root` password through the agent; audit-logged (`users.root_password_reset`). The password is never stored anywhere by the panel; it only travels browser, HTTPS, panel, unix socket, agent, `chpasswd`. SSH accepts it only when `PasswordAuthentication` is on and `PermitRootLogin` is `yes`; otherwise it is only for the provider's web console (Hetzner, OVH). The `/users` page reads the live sshd settings and says which case applies. Password rules: at least 12 characters, matching confirmation, no newlines.

### Linux (system) users

#### `listSystemUsers`

Read helper for the `/users` page: every Linux user the agent's filter considers a candidate (root plus UID >= 33, minus a service blocklist). The page splits them into "human" (root plus UID >= 1000) and service users for display. Null on a socket or agent error, so the page still renders and says the list could not be read.

#### `createSystemUserAction`

Creates a Linux account through the agent (`useradd -m` and `chpasswd`, optionally `usermod -aG sudo`). Admin-only: anyone with shell access on the host can pivot to root if they are in the sudo group, so this is a privileged operation. The password travels browser, HTTPS, panel, unix socket, agent, `chpasswd`, and is never persisted by the panel. Name lowercased and checked with `UNIX_NAME_RE`; shell defaults to `/bin/bash`; password at least 12 characters, matching confirmation, no newlines or colons (a colon would break the `chpasswd` `user:password` line). Audit message `sudo=<bool> shell=<shell>`.

#### `setSystemUserPasswordAction`

Resets an existing Linux user's password. Admin-only. Refuses `root` ("use the Root password section to change root's password"): operators use the dedicated `/system/root-password` endpoint through `setRootPasswordAction`. The agent does the same check; it is mirrored here to fail fast with a clearer message. Same password rules as create.

#### `deleteSystemUserAction`

Deletes a Linux account through the agent's `userdel` wrapper. Admin-only. `removeHome = true` passes `-r`, which wipes `/home/<name>` and the mail spool; the default false leaves the home directory in place in case the operator changes their mind. The agent itself refuses to touch `root` and reserved system accounts; the panel mirrors the `root` refusal (and the name check) for a faster, clearer error. When it is the last account that can log in over SSH the agent answers 409, returned as `needsForce`; the second try passes `force`. Audit message `remove_home=<bool>`.
