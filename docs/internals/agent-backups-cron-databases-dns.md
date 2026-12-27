# Agent: backups, cron, databases, diagnostics, DNS

This is the per-file reference for six agent handler files: `agent/src/handlers/backups.rs`, `agent/src/handlers/cron.rs`, `agent/src/handlers/databases.rs`, `agent/src/handlers/diag.rs`, `agent/src/handlers/dns.rs` and `agent/src/handlers/dns_check.rs`. It holds what the source comments of those files used to say (purpose, reasons, invariants, exact values, failure modes and what each test pins), anchored to the symbol each fact belongs to. `docs/INTERNALS.md` is the overview; read it first for how these pieces fit the panel as a whole.

## `agent/src/handlers/backups.rs`

restic backups and restores of the box, plus the database dumps that go into them. A backup run dumps MariaDB, PostgreSQL and panel.db into a root-only dump folder, runs `restic backup` over the backup roots, then `restic forget --prune` with the retention policy. A restore always lands in a new folder under `RESTORE_ROOT`, never over live paths.

### `RestoreReq`

- `snapshot`: a restic id or `latest` (checked by `validate_restore`).
- `target`: a new folder under `RESTORE_ROOT`; empty (the serde default) picks `<RESTORE_ROOT>/<snapshot>-<UTC time>`.

### `RESTORE_ROOT`

`"/srv/drive/restores"`. Restores only ever land here, each in a folder of its own, where the Files page can browse them. Reason: restoring over live paths (any absolute path used to be accepted, `/` included) overwrote running config with old copies in one step and could not be undone.

### `DEFAULT_PATHS`

The always-present backup roots: `/etc/nginx/sites-available`, `/etc/systemd/system`, `/etc/vps-panel`, `/etc/postfix`, `/etc/dovecot`, `/etc/rspamd`, `/etc/powerdns`, `/var/lib/vps-panel`, `/var/vmail`, `/srv/apps`, and `crate::handlers::files::DRIVE_DIR`. The last one is the operator's own files (the `/files` page, "Drive"); nothing else on the box holds a second copy of these, which makes them the content most worth having in restic.

### `DOCKER_VOLUMES`

`"/var/lib/docker/volumes"`. Docker's named volumes: the quick-install containers keep their data here (n8n's workflows and credentials, pgAdmin, Qdrant, Roundcube's settings and address books), and none of it was in any snapshot before this root was added. Only boxes with Docker have it, and restic fails a backup on a missing path, so it joins the default set only when it exists (it is in `OPTIONAL_PATHS`). Copied live, like `/srv/apps`.

### `WEBSITES`

`"/var/www"`. The static websites (folder-mode sites, `/var/www/<domain>`). The operator uploads these by hand, so nothing else on the box can rebuild them. The ACME webroot under it holds only throwaway challenge files and is left out (via `BACKUP_EXCLUDES`), as the server snapshot does.

### `DKIM_KEYS`

`"/var/lib/rspamd/dkim"`. The DKIM private keys of the mail domains. Their public halves are published in DNS, so a lost key means new DNS records at every domain and unsigned mail until they spread. They are secrets, like the panel's `.env` and the mailboxes already in every backup: the repository is encrypted and a restore lands in the root-only `RESTORE_ROOT`, with the files keeping their owner (`_rspamd`) and mode.

### `OPTIONAL_PATHS`

`[DUMP_ROOT, DOCKER_VOLUMES, WEBSITES, DKIM_KEYS]`. Backup roots that not every box has: restic fails a backup on a missing path, so these join the default set only when they exist. The dump folder is made by the dumps, which run first (so in a normal run it exists by the time the path list is built); there is no DKIM folder until mail is set up.

### `default_backup_paths` / `default_backup_paths_where`

`default_backup_paths` is what a backup without an explicit path list covers: `DEFAULT_PATHS` plus every `OPTIONAL_PATHS` entry that is a directory. `default_backup_paths_where` is the same with the "is this folder there" question passed in as a closure, so the choice can be tested without those folders existing.

### `validate_backup_path`

SECURITY: a requested backup path must be one of the panel's known backup roots (`DEFAULT_PATHS` or `OPTIONAL_PATHS`), or a path inside one (`p == root` or `p` starts with `root/`). It must also be absolute, contain no `..` segment and no control characters. Without this guard a caller could back up `/etc/shadow`, `/root/.ssh`, `/etc/letsencrypt` (TLS private keys), etc. into the restic repo and later exfiltrate them. The public MCP `backups.run` tool no longer forwards `paths` at all; this guard protects the remaining panel/admin callers and any direct agent callers.

### `validate_restore`

SECURITY: `restic restore <snapshot> --target <target>` runs as root and writes the archived tree under `target`. An unvalidated `target='/'` would overwrite `/etc`, `/srv/apps`, systemd units, etc.; a snapshot beginning with `-` would be parsed by restic as a flag (argument injection). So the snapshot is restricted to a restic id (non-empty, ASCII hex digits only) or `"latest"`, and the target to a clean absolute path. Returns the folder to restore into.

- An empty (after trim) target returns `<RESTORE_ROOT>/<snapshot>-<YYYYmmdd-HHMMSS UTC>`.
- Ordering: the trailing-slash trim happens only after the empty check, because `/` trims to `""` and must be refused, not read as "no target".
- The target must start with `RESTORE_ROOT/` (error: "restores go into a new folder under ..., not over live paths"); the name after it must be non-empty, with no empty, `.` or `..` segment and no control characters.
- An existing target is a `Conflict` ("already exists - restore into a new folder").

### `list`

Returns no snapshots (empty list) when `is_repo_initialized` says there is no repository; otherwise `restic snapshots --no-lock --json`, mapping `short_id`, `time`, `paths`, `hostname` and `incomplete` (the tag).

### `run`, `start`, `back_up`, `write_backup`

`run` (by hand) validates every explicit path with `validate_backup_path` and refuses while any `backups.` or `snapshots.` task (a server snapshot being made, pulled or imported) or a server reset is live. `start` makes the task with `create_alone`: `backups.run`, or `backups.run:auto` (`AUTO_KIND`) for one the schedule started. It tells `backup_schedule` when the run began and ended, holds `REPOSITORY` while it works, and after a complete backup marks the copy outside the server as wanted. `back_up` does the work and returns a `Finished` with a plain sentence for the page; the technical lines go into the task log.

1. `ensure_repo`; failure ends the task ("cannot open the backup repository").
2. `adopt_old_dump_root(OLD_DUMP_ROOT, DUMP_ROOT)`, logging the move when it happened.
3. Free space (`backup_space`), for the dump folder and, when it is a folder on this server, the repository. When it is short, `make_room` first applies the retention with `--max-repack-size 0` (which needs no space), only when a complete snapshot exists and no incomplete one, so it can never remove the only good one. Still short: the task fails and nothing was written.
4. `write_backup` under `Space::guard`: when the disk is almost full the running program is stopped, the dumps it was writing are deleted (`remove_cut_off_dumps`; the last dump of a stopped PostgreSQL stays, it cannot be made again) and `give_space_back` (`restic unlock`, `restic prune --max-repack-size 0`) removes the packs no snapshot refers to.
5. Dumps: `dump_mariadb`, `dump_postgres`, `dump_panel_db`. A failed dump fails the task (it used to be only a warning under a "succeeded" task), but the files are still backed up: failures are collected into `problems` and the run continues.
6. With a failed dump the snapshot gets the tag `vps-panel-no-database-dump` (`INCOMPLETE_TAG`). `restic backup --json` (`backup_args`) with one `--exclude=` per `BACKUP_EXCLUDES` entry over the requested paths or `default_backup_paths()`; output goes through `StatusThrottle`, and the sizes come from its `summary` line (`parse_summary`).
7. Exit code 3 means the snapshot was made, but some files could not be read (`/srv/apps` and Docker volumes are copied live, and files there change or vanish meanwhile). It still counts as a problem ("restic could not read some files, so this snapshot is incomplete"), but the run continues: ending there used to skip forget/prune, so on a server where this happens every run no snapshot was ever removed. Any other non-zero exit fails the task immediately.
8. When the dumps all succeeded and `DUMP_ROOT` was among the backed-up paths, the dumps of this run are in a snapshot from their new folder, so what an earlier version left in the old one (where it could not be moved) can go: `remove_old_dump_root`. The tagged snapshots of earlier runs go too (`forget_incomplete`), and `newest_complete` never picks one.
9. `restic forget <retention> --prune` (`prune_args`), only when every dump succeeded. With a failed dump nothing is removed and the task ends as failed: this snapshot has no complete database dump, so it must not push out an older one that has. The repository lives on the same disk by default: without pruning, every snapshot was kept forever until the disk filled. A failed prune is a problem ("old snapshots were kept").
10. The outcome is `ok` only when `problems` is empty; otherwise `partial` (it logs "backup finished with problems: ..."), and the task fails. `complete` is true when every dump worked and the default paths were used.

### `STATUS_EVERY` / `StatusThrottle`

`STATUS_EVERY` is 10 seconds: how often one of restic's progress lines goes into the task log. `restic backup --json` prints a `status` line many times a second for as long as it runs. Each one used to go into the task log, and the whole log is rewritten to panel.db every two seconds: an hour-long first backup left hundreds of thousands of lines there and in the browser. `StatusThrottle::keep` keeps one line starting with `{"message_type":"status"` per `STATUS_EVERY`; every other line (errors, the summary, plain text) is always kept.

### `RETENTION`, `retention`

`retention` turns the schedule into what restic keeps. Automatic backups off, or the usual choice (`keep` 0): `RETENTION`, plus `--keep-last 4` for every 6 hours and `--keep-last 2` for every 12, or only the last backup of a day would stay. A chosen number: `--group-by host --keep-last N`, for backups started by hand too.

`RETENTION` is `--group-by host --keep-daily 7 --keep-weekly 4 --keep-monthly 6`: the snapshots kept after each backup (restic forget). Counted per host, not per host and list of paths, which is restic's default: the snapshots made before a path joined the list (the dump folder, Docker's volumes) were a group of their own that no later backup added to, so its last seven days and six months were kept for ever.

### `BACKUP_EXCLUDES`

Rebuildable or transient trees left out of every snapshot: `node_modules`, `**/.next/cache`, `/var/lib/vps-panel/build-snapshots`, and `crate::nginx_template::ACME_WEBROOT` (only the challenge files of certificate orders, gone once the order is done; nginx serves it, so it is no website).

### `DUMP_ROOT`

`"/var/backups/vps-panel-db-dumps"`. Where database dumps are written before restic picks them up; a backup root of its own. Root-only, and under a folder only root can write. Deliberately not inside `/var/backups/vps-panel` next to it: that is the restic repository, which operators copy to other machines, and a dump is every database in plain text.

### `OLD_DUMP_ROOT`

`"/var/lib/vps-panel/db-dumps"`. Where the dumps were until they moved. `/var/lib/vps-panel` belongs to the panel's user, who could not read the root-only folder but could rename it away and put one of its own, or a link, in its place just before a backup wrote the next dump there. Snapshots from that time still hold the dumps under this path, and a restore puts them back under it (so it stays inside an allowed backup root).

### `adopt_old_dump_root`

Moves the dump folder of an earlier version to where it is now, with the dumps in it. Reason: written next to them, the new dumps needed their size a second time, and on a full disk every backup from then on would have failed at the dump. Rules:

- Only a real folder of the agent's own user (root, checked with `symlink_metadata` and uid) is moved, since the panel's user can put anything else in that place.
- Only when nothing is at the new place yet.
- Across filesystems the rename fails and the old folder stays until a backup has succeeded (then `remove_old_dump_root` deletes it).
- The old place can be changed between the look and the move: what arrived at the new place is looked at again, and anything that is not a root-owned directory is thrown out (`remove_dir_all`, else `remove_file`).
- Returns true when it was moved.

### `remove_old_dump_root`

Deletes the old dump folder; true when there was one. A link put in its place is removed itself, never followed. When `remove_dir_all` fails it is not a directory (a file somebody put there) and is removed with `remove_file`.

### `restored_dump_dirs`

Where a restored snapshot has its database dumps: `<target>/var/backups/vps-panel-db-dumps` (new location), then `<target>/var/lib/vps-panel/db-dumps` (what snapshots from before the move have).

### `private_dump_dir`

Creates `DUMP_ROOT/<name>`. Both levels are made root's (chown 0:0) as well as mode 0700, whatever they were before: a folder another user owns stays readable to it whatever its mode.

### `remove_old_dump`

Deletes the previous dump so the new one is a new file of root's. Written over in place it kept its owner (the panel user, after the old `chown -R`) and any hard link made to it while the folder was open.

### `dump_postgres`

`pg_dumpall` as the postgres user, when PostgreSQL runs (`systemctl is-active --quiet postgresql`). Installed but stopped (`postgres_installed`: a cluster folder under `/etc/postgresql`), its last dump stays in the backup and the run ends as failed with a sentence saying from when it is; without an earlier dump it counts as a failed dump. Uninstalled, the old dump is removed and there is nothing to do. Databases created on `/pg` were never backed up before this. Runs in a process group of its own (`run_streaming_limited`), so stopping it for lack of space stops `pg_dumpall` too and not only the shell. Writes `DUMP_ROOT/postgres/all-databases.sql` via `sh -c 'umask 077 && runuser -u postgres -- pg_dumpall > "$1"'`: runuser drops to postgres for the dump; root's shell writes the file into the root-only directory.

### `dump_panel_db`

A consistent copy of panel.db via `VACUUM INTO` to `DUMP_ROOT/panel/panel.db` (the old file is removed first). Copying the live file next to its WAL could capture a state that does not restore cleanly.

### `restore`

Validates with `validate_restore`, refuses while a `backups.` or `snapshots.` task is live, ensures `RESTORE_ROOT` exists with mode 0700, then spawns task `backups.restore:<snapshot>`: `remove_stale_locks`, `restic restore <snapshot> --target <target>`. Restored files keep their original owners and modes; the root-only parent keeps copies of secrets away from other local users. Afterwards it logs each of `restored_dump_dirs` that exists, because older snapshots have the dumps in another place than newer ones.

### `is_repo_initialized`

`restic snapshots --no-lock --latest 1 --json`, read by `repo_exists`: only `repo_is_missing` means there is no repository. Any other failure (a wrong password, a store that cannot be reached) is returned as an error, so the page and `backups.list` never show it as "no backups yet". `--no-lock`: reading the list needs none, and with a lock the page showed "No snapshots yet" for as long as a prune held its exclusive lock.

### `newest_complete`

The newest snapshot without `INCOMPLETE_TAG`, from `restic snapshots --json`: the one that is copied outside the server.

### `REPOSITORY`

Held by a backup, the copy outside the server and `forget_all`, one at a time: pruning needs the repository alone, and a copy holds a lock in it.

### `remove_stale_locks`

Runs `restic unlock` to remove the locks a killed restic left in the repository (the OOM killer during a prune, a power cut, an agent stopped mid-run). `restic unlock` only removes stale ones: of a process that is gone, or not refreshed for 30 minutes. With such a lock every later `forget --prune` failed with "repository is already locked", and after a killed prune so did the backup itself (as a misleading "init error") and every restore. Its failure is ignored: it fails when there is no repository yet, and `ensure_repo` creates it.

### `ensure_repo` / `ensure_repo_at`

`ensure_repo` removes stale locks, then calls `ensure_repo_at`, which creates the repository only when there is none. `restic snapshots --latest 1` succeeding means it exists. Otherwise `repo_is_missing` decides; when it is not missing the original error is returned. Reason: every failure of `restic snapshots` used to lead to `restic init`, so with a wrong `RESTIC_PASSWORD`, a repository that could not be reached or one that was locked, the backup ended with init's "config file already exists" and the real reason was never shown. When init itself fails, the error names both: "<init error> (restic init, tried because of: <snapshots error>)".

### `REMOTE_BACKENDS`

`sftp:`, `s3:`, `b2:`, `azure:`, `gs:`, `swift:`, `rest:`, `rclone:`: restic's backend prefixes, i.e. repository locations that are not a folder on this machine.

### `repo_is_missing`

True when a failed `restic snapshots` means there is no repository yet. restic 0.17 and later exit with 10 for exactly that. 0.16, which Ubuntu 24.04 has, exits with 1 for everything and says "unable to open config file ... Is there a repository at the following location?" when it cannot read the repository's `config`, also when that is the network's fault. So only a `Subprocess` error with code 10 or that message counts, and then:

- A remote repository (`REMOTE_BACKENDS` prefix) is taken at restic's word; `init` refuses a repository that exists anyway.
- For a local repository (optional `local:` prefix stripped) the folder itself is asked: no `config` and no keys in `keys/`. Keys without a config are what is left of a damaged repository; a new one made on top of it would hide that.

### `dump_mariadb`

`mariadb-dump --all-databases --single-transaction --quick --lock-tables=0 --routines --events --result-file DUMP_ROOT/mariadb/all-databases.sql`. It first deletes `/var/lib/vps-panel/mariadb-dump`: that old location was group-readable, so its copy is dropped.

### `repo_env` / `repo_env_owned` / `repo_env_from_cfg`

The restic environment: `RESTIC_PASSWORD` and `RESTIC_REPOSITORY` from the agent config.

### Tests

- `static_websites_and_dkim_keys_are_backed_up_when_the_box_has_them`: pins `WEBSITES` and `DKIM_KEYS` values; a box without mail has no DKIM folder (restic would fail on it), so it is left out while `/var/www` stays; with every folder present both are in; the always-there roots (e.g. `/var/vmail`) do not depend on the check, and with no optional folder neither `WEBSITES` nor `DUMP_ROOT` is in. An explicit run may name either root or a site or key inside it, but not the rest of rspamd's state (`/var/lib/rspamd`, `bayes.sqlite`) or a look-alike of either root (`/var/wwwx`, `/var/lib/rspamd/dkim-old`). The ACME webroot under `/var/www` (`/var/www/vps-panel-acme`, equal to `ACME_WEBROOT`) is excluded because it holds only challenge files.
- `restores_only_into_a_new_folder_under_the_restore_root`: `/`, `/etc`, the root itself, `..` and `//` targets are refused; a trailing slash is trimmed; an empty target gets `<root>/<snapshot>-...`; a non-hex snapshot is refused.
- `restic_progress_lines_are_thinned_out_and_nothing_else`: status lines are kept once per `STATUS_EVERY`; error, summary and plain lines are always kept.
- `old_backups_are_only_pruned_after_complete_database_dumps`, `a_repository_that_cannot_be_read_is_an_error_and_not_an_empty_list`, `a_backup_without_a_database_dump_does_not_count_as_the_newest_owner_2026_12_23`, `what_is_kept_only_changes_when_automatic_backups_are_on`, `the_size_comes_from_the_last_line_restic_writes`, `only_a_folder_on_this_server_is_watched_for_free_space`.
- `only_the_newest_backups_are_kept_and_never_none_of_them` (ignored, needs restic): the retention and the give-back prune against a real repository.
- `docker_volumes_are_a_backup_root_but_not_the_rest_of_docker`: volumes and paths inside them are allowed; `/var/lib/docker`, `/var/lib/docker/image`, a `..` escape and `/etc/shadow` are refused.
- `dumps_have_a_backup_root_of_their_own_outside_the_repository`: pins `DUMP_ROOT`; the repository itself (`/var/backups/vps-panel`), the rest of `/var/backups` and a look-alike are refused. The old place is still inside a backup root, because snapshots made before the move restore their dumps under it; pins both `restored_dump_dirs` paths. One retention for all of this host's snapshots, whatever paths they were made with (`RETENTION` starts with `--group-by host`).
- `the_old_dump_folder_moves_to_the_new_place_once`: nothing to move returns false; a real folder moves with its contents; never over what is already at the new place, and never a link (a symlink at the old place is left alone and nothing appears at the new one).
- `a_repository_is_only_created_where_there_is_none`: uses restic 0.16.4's error text word for word. Missing for: no folder, an empty folder (what the installer leaves), the `local:` form, and exit 10 (restic 0.17+ has an exit code for it). Not missing for: wrong password (exit 1 or 12), locked (exit 1 or 11), restic itself not installed (an `Io` NotFound). A repository that lost its config but still has keys is not empty (an empty `keys/` folder still counts as missing); one whose config is there was not missing, whatever restic said. A remote repository cannot be looked at, so restic's word counts.
- `a_wrong_password_is_reported_and_a_missing_repository_created` (ignored, "needs restic (cargo test -- --ignored)"): the same against the real restic (0.16.4 is what Ubuntu 24.04 has). Creates the repository; a second run finds it; a wrong password is reported as "wrong password" and never as "already exists"; damaged (the config is gone, the keys are not) is left alone with "unable to open config file" and no new config.

## `agent/src/handlers/backup_schedule.rs`

Automatic backups: when they run, what the last one said, and the report when none finishes in time. Off unless someone turned them on, and then nothing is said about the age of the newest backup.

- Settings (panel.db `settings`, JSON): `backups.schedule` (`Schedule`: `enabled`, `every`, `time`, `weekday` 0 = Monday, `keep` 0 = the usual thinning, `since` = when the times last changed) and `backups.state` (`RunState`: `handled_at`, `retry_at`, `retries`, `last`, `last_complete_at`, `repository_bytes`). Unreadable values count as the defaults. `load` and `update` are shared with `backup_offsite`.
- `slots`: the run times from 8 days before to 8 days after now, in the panel's time zone (`panel.timezone`, what the clock in the top bar shows; unknown = UTC). A time the clock change skips is an hour later, a repeated one is its first.
- `due`: the newest slot that has passed is newer than `handled_at`, or `retry_at` has passed. `handled_at` is the time a run started, so any number of missed slots is one backup. Saving other times sets it to now, so turning backups on does not start one at once.
- `RunState::end`: a failed automatic run is tried again after 60 minutes, at most twice per slot; a complete one, also by hand, ends the retries. A `partial` run is not tried again.
- `schedule_loop` / `tick`: every minute. `settle` ends a run that has no live task any more (an agent restart) as failed, so it is tried again, and pulls `handled_at` back when the clock went back. It starts nothing while any task is live (a waiting Tailscale login aside) or a panel update runs; `BLOCKS` closes the gap between that look and `create_alone`.
- `overdue`: automatic backups are on, and since the last complete one (or since the times changed) more than the interval plus a quarter of it (2 to 24 hours) has passed. Not in the first two hours after the agent started, which are for catching up.
- Routes: `GET /backups/status`, `PUT /backups/schedule` (only the fields sent change; unknown fields are refused).

## `agent/src/handlers/backup_space.rs`

Keeps a backup from filling the disk. `Room::reserve` is 5% of the filesystem, between 1 and 2 GiB: with less free a backup does not start (`shortage`), and with less than half of it free `guard` drops the running work, which kills its program. `room` measures the nearest folder that exists.

## `agent/src/handlers/backup_offsite.rs`

The optional copy to S3-compatible storage. `/etc/vps-panel/backup-offsite.json` (root, 0600) holds the address, bucket, folder, region and keys; the file being there is the "on". Turning it off deletes the file; what is in the storage stays. `backups.copy` in `settings` is the state (`CopyState`). Neither goes to another server with a server snapshot.

- `place_from`: https only and no path in the address; empty keys keep the saved ones, but only for the same address.
- `connect`: `restic cat config`, and only when the storage says the file is not there `restic init --from-repo ... --copy-chunker-params` (the same chunks, so later copies stay small). Test connection and Save both do this, so they also prove that writing works. The repository gets the same backup password; a folder that opens with another password is refused.
- `plain_reason`: restic's error as one sentence for the page. The original goes to the journal; restic never prints the keys.
- `copy_loop`: every 20 seconds, when a copy is wanted and its waiting time is over. It copies the newest complete snapshot, then applies the same retention there with `--prune`. It is not a task: it goes on by itself after a restart, so a panel update need not wait for it. `copy_unless_needed` drops it as soon as a backup, restore, server snapshot or reset starts; it begins again afterwards and skips what is already there.
- Failures: `RETRY_MINUTES`, reported once until a copy works (`notify::backup_not_copied`).
- `CACHE` (`/var/cache/vps-panel-backup-copy`): restic's cache for the storage, or every prune would download its index again.
- `password`: the backup password for the page, asked for behind the panel password (`confirmUser`).
- `a_backup_is_copied_to_s3_and_can_be_read_back` (ignored) needs restic and an S3 test server, e.g. `moto_server` with a bucket `backup-test`: `TEST_S3_ADDRESS=http://127.0.0.1:5000 cargo test -- --ignored s3`.

## `agent/src/handlers/cron.rs`

The panel's cron jobs: one file per job in `/etc/cron.d` (`CRON_DIR`), named `vps-panel-<uuid>`. Each file holds `# managed-by: vps-panel`, `# label: <label>`, `SHELL=/bin/sh`, `PATH=/usr/local/sbin:/usr/local/bin:/sbin:/bin:/usr/sbin:/usr/bin`, then the job line `<schedule> <user> <command>`, written atomically with mode 0644. `list` reads only `vps-panel-*` files, taking the `# label: ` line and the first line `parse_job_line` accepts.

### `create`

- The schedule must pass `is_valid_cron_spec`, the user `is_safe_username` (`^[a-z_][a-z0-9_-]{0,30}$`).
- The user must actually exist in `/etc/passwd` (`getpwnam` via `nix::unistd::User::from_name`). Without this, cron silently skips the job at runtime ("CRON: cannot find user xyz" in syslog) and the operator sees the schedule in the panel but the command never runs.
- The command may contain no control character at all: `\r` (not just `\n`) also ends a crontab line. It must not be blank.
- The schedule is normalised to single spaces; the label goes through `sanitize_label` (alphanumerics, space, `-`, `_`, `.`, at most 80 characters); the command through `escape_percent`.

### `delete` / `is_safe_id`

Ids must match `^[a-zA-Z0-9-]{1,64}$`; the file is removed if it exists.

### `is_valid_cron_spec`

Five fields cron itself accepts, each checked against its range: minute 0-59, hour 0-23, day of month 1-31, month 1-12, day of week 0-7 (7 is Sunday too). Each comma-separated item goes through `is_valid_cron_item`. Reason: only the characters used to be checked, so `0 25 * * *` or `*/0 * * * *` was saved and listed, and cron then refused the whole file ("bad hour"): the job never ran. Names like `@daily` are not accepted.

### `is_valid_cron_item`

One list item of a field: `*`, `N` or `N-M` (with `N <= M`), each with an optional `/step` where the step is at least 1. Numbers must be digits only: Rust's `parse` alone would take a leading `+`.

### `escape_percent`

Cron turns an unescaped `%` into a newline and feeds the rest to stdin, so `date +%F` was silently cut short at the first `%`. Every `%` is written as `\%`, except one the operator escaped already (an odd number of backslashes before it), which stays as typed.

### `parse_job_line`

A job line of a `/etc/cron.d` file: five schedule fields, the user, then the command (inner spacing kept, `\%` shown as `%`). None for comments, blank lines and `NAME=value` environment lines (first word has `=` with an alphanumeric/underscore name before it): panel jobs start with `SHELL=`/`PATH=` lines, and the list used to show "SHELL=/bin/sh" as the schedule with an empty command.

### Tests

- `env_lines_and_comments_are_not_jobs`: `SHELL=`, `PATH=`, `# label:` and blank lines are not jobs.
- `job_line_keeps_command_spacing_and_unescapes_percent`: extra spaces in the schedule collapse, the command keeps its inner double space, `\%` reads back as `%`.
- `schedule_fields_are_checked_the_way_cron_reads_them`: accepted and refused lists (out-of-range values, `*/0`, reversed ranges, empty list items, bare `-` or `/5`, `+5`, `5-`, `@daily`, wrong field counts).
- `percent_is_escaped_for_cron`.

## `agent/src/handlers/databases.rs`

MariaDB users, databases and grants for the Databases page, plus the SQL dump import. All statements go through the agent's MariaDB root pool (`state.mariadb`), except the dump import, which pipes the file through the `mariadb` command-line client.

### `DatabaseRow`

- `users`: `user@host` pairs holding db-level grants on this schema, read from `mysql.db`. Exact-name grants only: global `ON *.*` grants never appear in `mysql.db`, and wildcard-pattern grants (`ON \`%\`.*`) are deliberately not attached to every matching row. Both would list the same user on every database, which reads as noise. The UI documents this next to the column.

### `SetUserPassword`

- `host`: defaults to `localhost` (`default_host`).
- `password`: omitted means a server-generated random password.

### `RESERVED_USERS` / `RESERVED_DBS` / `is_reserved_user` / `is_reserved_db`

`RESERVED_USERS` are users an operator may not create, drop, or see in the list: `""` (anonymous), `root`, `mariadb.sys`, `mysql`, `sys`, `debian-sys-maint`, plus the panel's own service accounts that other parts of the stack rely on: `pdns`, `mail`, `panel`. `RESERVED_DBS` are databases that are hidden and never touched: the system schemas `information_schema`, `performance_schema`, `mysql`, `sys`, plus the panel's own data `pdns`, `mail`, `panel`. Both comparisons are case-insensitive; both helpers are `pub(crate)` for other handlers.

### `list_databases`

Lists `information_schema.SCHEMATA` minus reserved databases, with the grant holders from `mysql.db` (reserved users skipped). `mysql.db` stores the `Db` column as a LIKE pattern (`GRANT ... ON \`my_app\`.*` lands as `my\_app`), so each row is unescaped with `unescape_grant_db` before matching real schema names. Users are sorted by user then host and deduplicated: one chip per `user@host`, also when it holds the grant under both spellings of the name (`my_app` and `my\_app`).

### `unescape_grant_db`

Undoes the LIKE-escaping in `mysql.db.Db` (`my\_app` becomes `my_app`). A raw wildcard pattern like `%` survives unescaping but then never equals a real schema name, so pattern grants simply do not attach; that is intended.

### `grant_db_pattern`

A database name as `GRANT ... ON <name>.*` has to spell it: `_`, `%` and `\` are backslash-escaped. MariaDB reads `_` and `%` in that position as LIKE wildcards, so a grant on `shop_1` also opened `shopa1` and `shop11` to the user. Escaped, it covers that one database, and lands in `mysql.db` as `shop\_1` (what phpMyAdmin writes).

### `grant_db_spellings`

The names a grant on `db` can be stored under in `mysql.db`: escaped first (what a new grant uses), then plain; just one when escaping changes nothing. The column holds 64 characters and MariaDB refuses a longer name, so a name whose escaped form is over 64 characters only has the plain spelling.

### `is_no_such_grant`

MariaDB server error codes meaning "there is no such grant": 1141 for a database, 1147 for a table, 1403 for a routine.

### `quote_ident` / `quote_account`

`quote_ident` quotes a name read back from the grant tables as an identifier, doubling backticks only. Unlike `escape` it leaves a single quote alone, and inside backticks a backslash is literal under every sql_mode. `quote_account` builds `` `user`@`host` `` for a GRANT / REVOKE; the anonymous user has no identifier spelling and is written `''`. `quote_account` is `pub(crate)`.

### `revoke_statements`

The two statements that take everything an account holds on a target (`db`.*, a table, `PROCEDURE db.name`): `REVOKE GRANT OPTION ON ...` first, then `REVOKE ALL PRIVILEGES ON ...`. Ordering matters: once REVOKE ALL PRIVILEGES has removed the row, revoking GRANT OPTION fails with "no such grant", and left for last, GRANT OPTION is the row that stays behind.

### `revoke_grants_of_dropped_db`

MariaDB keeps every grant on a database when the database is dropped: the rows stay in `mysql.db` (and, for grants on one table, column or routine, in `tables_priv` and `procs_priv`). A database created later under the same name was open to the old users from its first second. This function collects (target, user, host) for:

- `mysql.db` rows under both spellings from `grant_db_spellings`. A pattern that covers several databases (`shop%`) is somebody's deliberate choice and stays.
- `mysql.tables_priv` rows for the database; column grants have their row in `tables_priv` too, and go with it.
- `mysql.procs_priv` rows whose `Routine_type` is `FUNCTION`, `PROCEDURE`, `PACKAGE` or `PACKAGE BODY`.

It runs `revoke_statements` for each, ignoring only "no such grant" errors, then `FLUSH PRIVILEGES` when anything was found. Returns how many grants were removed.

### `create_user` / `set_user_password`

Validate with `validate_ident` / `validate_host` and refuse reserved users. The password comes from `password_or_random`. MariaDB does not accept `?` placeholders in `CREATE USER ... IDENTIFIED BY` (nor in `ALTER USER ... IDENTIFIED BY`), so the password is inlined as an escaped string literal (`escape_string`).

### `create_database`

`CREATE DATABASE` with `utf8mb4` / `utf8mb4_unicode_ci`; reserved names refused.

### `grant`

Validates the user with `validate_ident` and the database with `validate_lenient` (a dump may have brought a name the create form refuses), refuses reserved users and databases, checks the privilege string with `is_valid_priv`, then `GRANT <privs> ON <spelling>.* TO user@host` and `FLUSH PRIVILEGES`. It normally uses the escaped spelling. Exception: a grant made before names were escaped sits in `mysql.db` under the plain name; when the account holds only the plain row, that row is extended in place. Reason: MariaDB applies only the most specific row, so a second, escaped row with fewer privileges would take away what the old one gives.

### `revoke`

Drops a user's db-level grants: the inverse of `grant`, wired to the remove button on the Granted-users chips. Validation is `validate_lenient` rather than `validate_ident`: the chip values come from `mysql.db`, where hand-created users and databases may legally carry characters the panel's own create forms refuse (dots, dashes, leading digits), and a chip the column can show must also be revocable. The chip shows the plain name; the grant behind it is stored escaped (`my\_app`: this panel, phpMyAdmin) or plain (`my_app`: older panel grants, the mysql CLI). REVOKE only finds the spelling it is given, so an escaped grant could be shown but never removed; both spellings are tried, and 1141 (no such grant) is the answer only when neither is there. After each successful `REVOKE ALL PRIVILEGES`, a `REVOKE GRANT OPTION` follows: REVOKE ALL PRIVILEGES leaves the `mysql.db` row behind when the user also held GRANT OPTION, and clearing that needs its own REVOKE, which errors with 1141 when the user never had it; exactly that error is swallowed. Ends with `FLUSH PRIVILEGES`.

### `DeleteUserQuery` / `is_safe_db_host` / `delete_user`

`host`: drop only `user@host`. Omitted: every host of the user (the old behaviour, kept for API callers that mean it). The Databases page lists one row per `user@host` and always sends the row's host: dropping `app@%` used to remove `app@localhost` too. `is_safe_db_host` allows 1 to 255 characters of ASCII alphanumerics and `.`, `%`, `_`, `:`, `-`. Each host gets `DROP USER IF EXISTS`, then `FLUSH PRIVILEGES`.

### `delete_database`

The name goes through `validate_lenient`. `DROP DATABASE IF EXISTS`, then `revoke_grants_of_dropped_db`. Ordering: the revoke happens after the drop, never before it, so a drop that fails does not leave the database there with its users locked out. When the revoke fails, the error says the database was dropped but not all grants could be removed, and that a new database of this name would be open to the users that had them. A successful revoke of at least one grant is logged with `tracing::info!`.

### `IMPORT_HEADER_SCAN_BYTES`

256 KB: how much of the dump's head is scanned for CREATE DATABASE / USE. Both statements sit within the first couple of KB of every mariadb-dump / mysqldump file that carries them; 256 KB leaves room for oversized comment banners. A `USE` buried gigabytes into an `--all-databases` dump is out of scope by design (documented limitation).

### `ImportSql` / `ImportSqlAccepted`

- `root`: the `/files` root id the staged dump lives in (normally `drive`).
- `path`: root-relative path of the `.sql` file (e.g. `sql-dumps/backup.sql`).
- `target_db`: target database for dumps WITHOUT their own CREATE DATABASE / USE header; ignored when the dump names its own database.
- `create_target`: create `target_db` (utf8mb4) if missing; headerless dumps only.
- `drop_first`: `DROP DATABASE IF EXISTS` before importing, for a clean re-import.
- Response `database`: the database the import targets (detected from the dump header, or the caller's choice for headerless dumps). `dump_defines_db`: true when the dump carries its own CREATE DATABASE / USE statements.

### `import_sql`

Imports a staged `.sql` dump into MariaDB by piping it through the `mariadb` CLI as a background task.

- Why the CLI and not the `mysql_async` pool: dumps taken with `--routines` / `--triggers` carry client-side `DELIMITER` blocks, and dumps from MariaDB 10.11.8+ open with the sandbox-mode line (`/*M!999999\- ... */`); both are mariadb-client features no server-protocol driver can execute. Piping through the client is also exactly the documented manual flow (`mariadb < dump.sql`), which this handler automates. Running as root over the unix socket is what lets DEFINER clauses import unchanged.
- The import runs detached from the HTTP request: a multi-hundred-MB dump takes minutes, and a connection-bound import would be killed half-done by any proxy timeout. Progress (bytes fed of total) streams into the task log.
- SECURITY: the dump executes arbitrary SQL as MariaDB root. That is the same trust level as `/terminal`: admin-only and audited on the panel side, not filtered here. The reserved-database check catches the honest mistake (a dump whose header targets `mysql`, `pdns`, ...); it is not a boundary, since a hostile dump could switch databases mid-file where no cheap scan would see it. What a dump cannot do is make the client (which runs as root) run programs or read files of this machine: the client's own commands are switched off (`client_guard`) and it sends no local file (`--local-infile=0`).

Steps, in order:

1. Resolve the file through the `/files` jail with download's read-primitive rules (`files::resolve_read_file`: leaf canonicalised, protected list applied to the resolved target). Empty files and non-`.sql` extensions are refused (the message tells the operator to gzip the download, not the import).
2. Read the header (`read_dump_header`) and detect the database (`detect_dump_database`). Without one, `target_db` is required. A detected name is checked with `validate_detected_db`, a caller-chosen one with `validate_ident`; reserved databases are refused.
3. A headerless dump that is neither creating nor dropping its target must land in a database that actually exists.
4. Disk headroom: a dump expands into InnoDB files at roughly its own size or more (indexes), and everything on this box shares one partition, so filling it takes down mail, Postgres, nginx and the panel, not just this import. Required free space is `max(size * 1.5, 1 GiB)` on the dump's filesystem (`files::available_bytes`); less is a `Conflict`.
5. Refuse while any `db:import:` task is live. This is double-click / double-tab protection, not a hard lock: a race between this check and task creation is possible but harmless beyond two imports contending (the second one's SQL errors surface in its log).
6. Create task `db:import:<db>` and spawn `run_import_task`. It is told whether the dump creates its own database only when it defines one and `dump_creates_database` is true.

### `detect_dump_database`

Pulls the database a dump targets out of its header. mariadb-dump (and mysqldump) write one of these near the top when the dump carries its own database:

```
CREATE DATABASE /*!32312 IF NOT EXISTS*/ `Name` /*!40100 ... */;
USE `Name`;
```

Patterns tried in order (multi-line, case-insensitive, anchored at line start): CREATE DATABASE with a backtick-quoted name (allowing an optional versioned `/*!NNNNN IF NOT EXISTS*/` or plain `IF NOT EXISTS` between keyword and name); CREATE DATABASE with a bare name (`[A-Za-z0-9_$]+`); `USE` with a quoted name; `USE` with a bare name.

### `dump_creates_database`

True when the header has a CREATE DATABASE statement of its own (at a line start, so a comment that mentions it does not count). A dump that only says `USE` (Adminer, `mysqldump --no-create-db`) needs its database to exist before the import starts.

### `validate_detected_db` / `validate_lenient`

`validate_detected_db` applies `validate_lenient` because the dump named its own database, so the name never came from a form field. `validate_lenient` is loose validation for names that already exist inside MariaDB (a dump's own database, a grant row from `mysql.db`) rather than arriving from a panel form. `validate_ident` would refuse legal names like `2024_data` or `app.prod`, but a name the engine holds must remain operable on. It requires length 1 to 64 and refuses control characters, backticks, single and double quotes and backslashes: those would survive into DDL mangled by `escape` (which doubles quotes meant for string contexts), so a statement against such a name would silently target the wrong thing.

### `mariadb_socket_path`

The CLI needs the raw socket path, so it is pulled out of `socket=` in `MARIADB_URL` (e.g. `mysql://root@localhost:3306/mysql?socket=/var/run/mysqld/mysqld.sock`), up to the next `&`. Default when absent: `/var/run/mysqld/mysqld.sock`.

### `client_command`

The client with what every run of it gets. The client's `\e` / `edit` command starts `$EDITOR` (vi when unset) on the statement so far, with the rest of the dump still on its stdin, so the dump then types into vi, `:!command` (a shell command from inside vi) included; the sandbox mode allows `\e`. Setting `EDITOR` and `VISUAL` to `true` makes it do nothing. The agent's own secrets (`crate::exec::AGENT_SECRET_ENV`) are removed from the client's environment, as in `exec.rs`.

### `find_mariadb_client`

Ubuntu's mariadb-client ships the binary as `mariadb` with a `mysql` compat symlink; other setups only have `mysql`. Tries `mariadb` then `mysql` with `--sandbox --version` and returns the one that is there and whether it has a sandbox mode (`--sandbox`, MariaDB 10.11.8+): the binary itself is asked, and an older one answers "unknown option". Only a yes is remembered (in a `OnceLock`), because the client can be updated under a running agent. Neither binary present is a NotFound error telling the operator to install mariadb-client.

### `client_guard`

The option that keeps a dump from running the client's own commands, which act on this machine as root: `\!` / `system` (a shell command) and `\.` / `source` (another file run as SQL). They work anywhere in the input, also in the middle of a line and inside `/*! */`, so no filter over the dump's text can be trusted to find them (where a string ends depends on the sql_mode the dump itself sets). The client refuses them itself:

- `--sandbox` where the client has it: those commands stop the import with "Not allowed in the sandbox mode", everything else is as before. Dumps from mariadb-dump 10.11.8+ ask for the same in their first line.
- `--binary-mode` on an older client (and Oracle's `mysql`), which rejects `--sandbox`: every client command except DELIMITER and `\C` is off and stops the import as an unknown command or a syntax error. It also stops translating `\r\n` and accepts NUL bytes, which only makes the import closer to the file.

A dump without such commands imports as it did before, with either option.

### `SANDBOX_COMMENT` / `without_sandbox_comment`

`SANDBOX_COMMENT` is `/*M!999999\- enable the sandbox mode */`, the first line of every dump written by mariadb-dump 10.11.8+. A client that knows it enters the sandbox mode; an older one stops right there with "Unknown command '\-'". `without_sandbox_comment` gives the start of a dump as a client without a sandbox mode has to get it: without that comment, and only when it is at the very start. Only the comment goes, not its line, so the line numbers in the client's errors stay those of the file.

### `read_up_to`

Reads until the buffer is full or the file ends.

### `ImportEv` / `spawn_line_drain`

Events flowing from the pump and output-drain tasks back to the task log. The channel indirection exists because `TaskHandle` is consumed by `finish()` and so cannot be shared across spawned readers. Variants: `Line` (a line of client stdout or stderr), `Progress` (bytes fed to the client's stdin so far), `PumpDone` (the stdin pump finished: total bytes, or why it stopped early). `spawn_line_drain` caps lines at 200 per stream so a chatty client cannot balloon the task log, sending one "further client output truncated" line at 201, and keeps draining past the cap, because a full pipe buffer would block the child.

### `import_error_hints`

Maps the most common import failures to a one-line fix. The raw client error (with its line number) is already in the log; these just save the operator a search:

- `max_allowed_packet` or "server has gone away": raise `max_allowed_packet` (e.g. `max_allowed_packet = 256M` under `[mysqld]` in `/etc/mysql/mariadb.conf.d/`) and re-run.
- "Not allowed in the sandbox mode": the dump has a client command that runs a program or reads or writes a file on this server (`system`, `source`, `tee` and their backslash forms); an import does not run those, remove that line and import again.
- "disabled the local infile capability": the dump has a LOAD DATA LOCAL INFILE statement, which makes the client send a file from this server to the database; an import does not do that, a dump carries its rows as INSERT statements.
- "Unknown command '\-'": the comment at the very start is already taken out for a client that does not know it, so this one is further down: the dump has the 10.11.8+ sandbox-mode line after its first line (two dumps joined into one file?) and the client is too old; update mariadb-client.
- Otherwise, without sandbox mode, when `names_client_command` matches: the client is older than 10.11.8 so the import runs with client commands switched off, and the dump uses one; update mariadb-client or remove that line.

### `names_client_command`

True when the client reported one of its own one-letter commands as unknown (`Unknown command '\g'.`), which is what `--binary-mode` makes of them. The letters checked are `?!.#cdeGghnPpqRrsTtuWw`. A stray backslash (`'\\'`, `'\0'`) is reported the same way and is not one.

### `run_import_task`

1. Logs the file, its size in MB and target, and whether the dump carries its own CREATE DATABASE / USE or is headerless.
2. Finds the client before the DROP below: without a client there is nothing to import, so nothing is dropped. Without sandbox mode it logs that the client is older than 10.11.8 and runs with `--binary-mode`.
3. Pre-steps through the pool (the same connection identity as the CLI) when `drop_first` or (headerless and `create_target`): `DROP DATABASE IF EXISTS` when asked, then, unless the dump creates its own database, `CREATE DATABASE IF NOT EXISTS` (utf8mb4). A headerless dump will not recreate what was just dropped (and cannot create a brand-new target either). The same holds for a dump that only says `USE`: after the DROP its first statement used to fail with "Unknown database" and the old data was gone.
4. Client arguments: `--socket=<socket> -u root --default-character-set=utf8mb4 --max-allowed-packet=1G`, the `client_guard` option, and `--local-infile=0`. LOAD DATA LOCAL INFILE has the client send any file root can read (`/etc/shadow`, the panel's `.env`) into a table the dump names; both sides allow it by default, the sandbox mode too. Only headerless dumps get a database argument: a dump with its own CREATE DATABASE may target a database that does not exist yet, and the client refuses to start in a missing one.
5. The file is fed by the agent itself instead of handing the client a file descriptor: counting bytes here is what turns a silent multi-minute import into a progress log. Buffer 256 KB; a `Progress` event every 32 MB. Without sandbox mode the first `SANDBOX_COMMENT.len()` bytes are read separately and passed through `without_sandbox_comment`, because this client would stop at the comment. A write error (broken pipe) means the client exited early (SQL error); the exit code and stderr carry the real story, so feeding stops. Dropping stdin at the end gives the child EOF.
6. All three senders are owned by spawned tasks, so the receiver closes when the pump and both drains are done. Progress lines read "fed X MB of Y MB (P%)".
7. Exit 0 counts only when every byte of the file was used (`dump_not_used_to_its_end`): else the task fails and says the database may hold only part of the dump. Then a verification query logs the table count and the engine's row estimate for the database. Non-zero exit: logs the code, any early pump stop, and `import_error_hints`.

### `validate_ident` / `validate_host` / `is_valid_priv` / `escape` / `escape_string`

`validate_ident`: `^[A-Za-z_][A-Za-z0-9_]{0,63}$`. `validate_host`: `^[A-Za-z0-9_.\-%:]{1,255}$`. `is_valid_priv` accepts exactly `ALL PRIVILEGES`, `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `CREATE`, `DROP`, `ALTER`, `INDEX`, `REFERENCES`, `USAGE`, or `SELECT, INSERT, UPDATE, DELETE`. `escape` doubles backticks and single quotes; `escape_string` escapes backslashes and single quotes for string literals.

### `password_or_random` / `random_password`

The caller's password, or a generated one. An empty string counts as none: `IDENTIFIED BY ''` made an account that logs in without a password (the MCP `db.create_user` tool passes `""` through). Generated passwords are 24 random bytes, base64url without padding.

### Tests

- `grant_names_are_escaped_and_read_back`: `grant_db_pattern` escapes `_` and `%`; what the Granted-users column reads back from `mysql.db` round-trips; a grant stored unescaped still shows under its database. Spellings: one for a plain name, two for `shop_1`; a 60-character name with 5 underscores would not fit `mysql.db` escaped and has only its plain spelling; one that fits has two.
- `a_use_only_dump_does_not_create_its_database`: a mariadb-dump header is detected and creates; an Adminer USE-only header is detected but does not create; a comment that mentions CREATE DATABASE is not a statement.
- `an_empty_password_is_replaced_by_a_generated_one`.
- `grants_of_a_dropped_database_are_revoked_under_any_name`: exact REVOKE statements for an escaped name, GRANT OPTION first; names as they come out of the grant tables keep quotes and backslashes, only a backtick is doubled; the anonymous account is `''@...`.
- `the_client_is_told_not_to_run_its_own_commands`: `client_guard` values; the client environment sets `EDITOR` and `VISUAL` to `true` (the editor a dump could start) and removes `AGENT_TOKEN` (the agent's secrets).
- `the_sandbox_comment_is_taken_out_for_a_client_that_does_not_know_it`: the rest of line 1 stays, so line numbers do not move; dumps without it are unchanged; only at the very start.
- `a_refused_client_command_gets_a_hint`: one hint each for the sandbox refusal, an unknown command under `--binary-mode`, a joined dump's sandbox line, and LOAD DATA LOCAL INFILE; a stray backslash is not a client command with either client; an ordinary syntax error gets no hint.
- `client_commands_in_a_dump_do_not_run` (ignored; needs the mariadb client and a server it may create and drop `import_guard_test` on, run with `IMPORT_TEST_SOCKET=/run/mysqld/mysqld.sock cargo test -- --ignored`): runs dumps with `\!`, `system`, `source` and `\e` through the real client (`\!` at a line start, mid line, after a statement, inside a versioned comment, as `SYSTEM`, after a string whose end is moved by `NO_BACKSLASH_ESCAPES`, after `\C gbk`; a `source` of another file; a LOAD DATA LOCAL INFILE; the editor) and asserts that none may run (the marker file never appears) and each import task fails. For the editor case: after `\e`, vi would read what follows as keystrokes; 70,000 padding newlines push the `:!` past what the client has already read. The charset (`\C gbk`) case needs the raw byte 0x81, not U+0081 encoded as UTF-8, so the test file is built byte by byte. It then imports a genuine mariadb-dump file (sandbox line, data with backslashes and the word "system" inside strings, a DELIMITER-wrapped procedure), with LF and with CRLF line ends, and asserts it succeeds with the data intact and one routine created.

## `agent/src/handlers/diag.rs`

System information for the dashboard: uptime, load, memory, disks, CPU count and network counters (`sysinfo`), and the "What uses the space" folder sizes on `/` (`folder_sizes`).

### `sysinfo` / `parse_meminfo` / `num_cpus_from_proc` / `net_counters`

Read from `/proc/uptime`, `/proc/loadavg`, `/proc/meminfo` (`MemTotal`, `MemAvailable`, `SwapTotal`, `SwapFree`, in kB; `parse_meminfo` is `pub(crate)`), `/proc/cpuinfo` (count of `processor` lines, at least 1) and `/proc/net/dev` (receive and transmit bytes per interface, `lo` skipped). Unreadable files give zeros.

### `disk_usage`

`df -B1 --output=target,size,avail` excluding pseudo and overlay filesystems whose stats just reflect the underlying disk:

- `tmpfs`, `devtmpfs`: in-memory, irrelevant for storage planning.
- `overlay`: every Docker layer mount inherits the stats of `/` and would otherwise appear as a duplicate row.
- `squashfs`, `fuse.snapfuse`: snap package mounts (read-only, identical).

A path-level filter then catches mounts that slipped through (e.g. bind mounts under `/var/lib/docker` that are not typed as `overlay`): mounts under `/var/lib/docker/`, `/var/snap/`, `/snap/`, `/run/`, `/proc/`, `/sys/` are dropped. A failing `df` gives an empty list.

### Folder sizes (dashboard "What uses the space")

#### Constants

- `FOLDER_CACHE_TTL`: 600 s. How long a measurement is served from memory. `du` reads every inode of Docker's layers and every node_modules tree, so a dashboard visit must not start one each time.
- `FOLDER_REFRESH_MIN`: 30 s. A refresh asked for within this long of the last measurement reuses it (a double click, two tabs).
- `DU_TIMEOUT`: 120 s. One `du` gives up after this; its folder then shows as not measured.
- `DU_PARALLEL`: 3 `du`s running at once, each at low CPU and IO priority, so a measurement never starves the apps of disk.

#### `FolderKind`

Serialized lowercase. `Data`: something people or apps keep. `System`: the OS, the panel and the tools it needs. `Cache`: downloads that are fetched again when needed, safe to clear. `Leftover`: left behind by builds and updates.

#### `FOLDERS`

Folders worth knowing the size of on `/`, each with a label and kind (the list in the source is the reference for labels: apps and their npm cache, Docker, MariaDB, PostgreSQL, mailboxes, Drive, static websites, panel data, its trash (emptied after 30 days), database dumps, build snapshots, panel npm cache, panel install and `app.prev` (kept until the next update), root's Rust toolchain, cargo and its registry, root's npm and other caches, logs and the journal, apt caches, system backups, `/home`, `/tmp`, `/swapfile`, `/usr`, snapd). One nested in another listed folder is shown under it and not counted twice. Missing paths, symlinks and paths on another filesystem are left out. The panel's source checkout (`REPO_DIR`, from `handlers::system::repo_dir()`) is added at run time by `measure_folders`, with its `target` folder as `Leftover` ("Rust build output of panel updates, rebuilt on the next one").

#### `FolderSize` / `FolderSizes`

- `FolderSize.parent`: the listed folder this one sits in; its bytes are part of that one's.
- `FolderSize.bytes`: None when `du` failed or timed out.
- `FolderSizes.used_bytes`: blocks in use (`df` Used). `total - used - avail` is the filesystem's reserve for root.

#### `folder_sizes`

`GET /sysinfo/folders[?refresh=true]`: how much of `/` each key folder takes. Served from memory for `FOLDER_CACHE_TTL` (or `FOLDER_REFRESH_MIN` when `refresh` is set); one measurement at a time, because the cache mutex is held while measuring.

#### `measure_folders`

Keeps each wanted path once, only when it exists, is not a symlink and is on the same device as `/`, then runs `du_bytes` over them with `DU_PARALLEL` concurrency and attaches `parent_of`.

#### `parent_of`

The closest listed folder `path` sits in (the longest listed prefix followed by `/`; a shared name prefix such as `/var/lib/vps-panelx` is not nesting).

#### `du_bytes` / `parse_du_total`

Bytes on disk under `path`, this filesystem only: `nice -n 19 ionice -c 2 -n 7 du -s -x -B1 -- <path>`, killed on drop, under `DU_TIMEOUT`. `du` exits 1 when a file vanished or could not be read mid-walk (Docker, logs) but still prints the total, so its output is read whatever the exit code. `parse_du_total` takes the first field of the last line.

#### `root_fs_usage`

(size, used, avail) of `/` in bytes, as `df -B1 --output=size,used,avail /` reports them.

### Tests

- `parent_is_the_closest_listed_ancestor`: nested folders resolve to the nearest listed ancestor; a shared name prefix is not nesting.
- `du_total_is_the_first_field_of_the_last_line`: empty and error output give None.

## `agent/src/handlers/dns.rs`

The PowerDNS side of the panel: zones and records in the `pdns` MariaDB database (PowerDNS's gmysql backend schema), the shared NS pair, SPF, DKIM, glue and per-zone IPv6.

### `ZoneRow`

- `ipv6`: IPv6 is on for the zone (`ipv6_enabled`).
- `note`: why IPv6 is off although it was asked for; omitted from JSON when None.

### `CreateZone`

- `ipv6`: IPv6 on or off for the new zone; None follows the `ipv6.new_domains` setting.

### `CreateRecord` / `default_ttl`

`ttl` defaults to 3600; `prio` to 0.

### `UpdateRecord`

- `name`: new record name. Accepts the same forms as `CreateRecord.name`: `@` or empty is the zone apex; a name that already ends in `<zone>` is used verbatim; a label becomes `<label>.<zone>`. The zone is looked up from the record's existing `domain_id`, so the caller does not need to supply it (and cannot accidentally move a record across zones from this endpoint).
- `type`: new record type (e.g. switch A to CNAME), validated against the same allow-list as `CreateRecord.type`. The content field is independent; callers that change A to CNAME should also send `content` so the cell value is not a stale IP string.

### Constants

`PDNS_DB` is `"pdns"`, `DKIM_DIR` is `"/var/lib/rspamd/dkim"`, `DKIM_SELECTOR` is `"default"`. `PDNS_INITIALIZED` remembers that `ensure_pdns_schema` ran in this process. `PDNS_SCHEMA` is `pdns_schema.sql` included at compile time (`pub(crate)`).

### `format_spf`

Builds the canonical SPF TXT content (quoted) for a zone given the resolved server IPs: `v=spf1 mx [ip4:<v4>] [ip6:<v6>] -all`. Always hard-fail (`-all`); operators relax to `~all` by editing the record manually if they need to. The `mx` mechanism stays so receivers still accept mail from whatever MX is published; the explicit `ip4:` and `ip6:` mechanisms anchor the policy to the panel's actual addresses so reputation services and forwarders can attribute the traffic correctly.

### `resolve_ns_pair` / `ns_pair_for` / `ns_in_zone`

`resolve_ns_pair` reads the `dns.ns_pair` setting from panel.db. If set as `ns1.host,ns2.host`, it returns the parsed pair (lowercased, no trailing dot). If unset, malformed or empty it returns None, and callers fall back to the per-zone default. `ns_pair_for` returns the NS pair to use for a given zone: the configured shared pair if set, otherwise `ns1.<zone>`, `ns2.<zone>`. `ns_in_zone` is true if the NS hostname lives inside this zone (equal to it or ending in `.<zone>`) and therefore needs an in-zone A record; false for an external NS host like `ns1.example.net` when reconciling `example.com`.

### `pdns_conn` / `is_unknown_database` / `ensure_pdns_schema`

`pdns_conn` returns a pool connection switched to `pdns`. On MariaDB error 1049 (unknown database) it bootstraps the schema and retries. `ensure_pdns_schema` creates the database (utf8mb4 / utf8mb4_unicode_ci) and runs `PDNS_SCHEMA` split on `";\n"`, once per process.

### `list_zone_names`

Just the names of managed PowerDNS zones: a cheap helper for other handlers that need to check parent-zone existence without paying for the per-zone record-count query that `list_zones` does.

### `list_zones` / `create_zone`

`list_zones` returns every zone with its record count and IPv6 state (`ipv6_states_on`). `create_zone` creates via `create_zone_inner`, then asks `mail::publish_for_new_zone` to publish mail records; a problem there is only logged as a warning ("zone ... created, but ...").

### `zone_ns`

The NS records at the apex of `zone` as this panel's PowerDNS serves them (enabled only), lowercased without the trailing dot. None when the zone is not hosted here.

### `ns_pair` / `ns_pair_view` / `zone_notes`

`GET` the NS view: `mode` is `shared` (a `dns.ns_pair` is set) or `per_zone`; with a `zone` query it adds whether the zone is hosted here, the NS it serves, its IPv6 state and the glue hosts (the pair's in-zone hosts with the server IPv4, and the IPv6 only when the zone has IPv6 on), plus plain-language notes for the operator (register child name servers at the registrar, reconcile when served NS differ, add the zone first when it is not hosted). A note always says both names are this one server; there is no second name server. For an unhosted zone the IPv6 state is what a new zone would get (server has IPv6 and `ipv6.new_domains`).

### `create_zone_inner`

Programmatic counterpart to `create_zone` for in-agent callers (e.g. the panel-host setup task in `system.rs`): same behavior, no Axum extractors.

- IPv6 is as asked, else the server-wide default for new domains, and only with an address to publish (`server_ip::server_ipv6`). When IPv6 was explicitly asked for but the server has no IPv6 address, `note` says IPv6 is off and how to set the address (`SET_ADDRESS`).
- One transaction: a zone that fails half-way is not left behind with some of its records.
- Seeds SOA (`<ns1> hostmaster.<zone> <YYYYmmddHH> 10800 3600 604800 3600`) and the two NS records; with a server IPv4: A records for the apex, `www` and `mail`, A records for the NS hostnames only when they live inside this zone (per-zone NS mode; with a shared NS pair such as `ns1.example.net`, those A records belong in that other zone, not this one), and `CAA 0 issue "letsencrypt.org"`. Without an IPv4 only SOA and NS are seeded (logged as a warning). With IPv6, the matching AAAA records.
- The IPv6 choice is stored (`store_ipv6`) either way, so the zone keeps it whatever its records say later. `zones_changed` runs after commit.

### `types_at` / `cname_at`

`types_at`: the types (uppercased) of the records already at `name` in the zone, except `exclude_id`. `cname_at`: is `name` a CNAME? Automatic writers (SSL preflight A/AAAA, reconcile, mail records) skip such a name instead of adding a record next to it (`pub(crate)`).

### `check_cname_rules`

DNS allows a CNAME only as the single record at its name, and never at the zone apex, where the SOA and NS records live. The panel used to accept both: a CNAME added next to a domain's apex MX and SPF (2026-09) made resolvers follow it and silently rerouted that domain's mail. Refuses a write that would break the rule, for the record `exclude_id` (an edit) or a new one (None): a CNAME at the apex, a CNAME next to other records, or another type next to a CNAME.

### `insert_record`

Inserts with TTL 3600 and `disabled = 0`.

### `ReconcileResp`

`added`, `updated`, `unchanged`, `non_standard_extras`, and `removed`: AAAA records of this server taken out because IPv6 is off for the zone.

### `reconcile_zone`

Brings an existing PowerDNS zone up to the panel's standard shape. Never deletes user-added records, with one exception: in a zone the operator switched IPv6 off for, AAAA records that name this server go (`plan_ipv6`). A zone that only counts as off keeps what it has (`removes_ipv6`). An AAAA that points elsewhere is never touched. Records that do not fit the standard template are reported under `non_standard_extras` so the operator can clean them up by hand if they want. Targets the same record set `create_zone` seeds, plus the per-mail-domain DKIM/SPF/DMARC/MX rows if a row exists in `mail.virtual_domains` for the zone. The AAAA records and the SPF `ip6:` term follow the zone's IPv6 choice: on adds what on means, off removes it. Reconcile used to add them to every zone, and so put back AAAA records an operator had deleted.

Steps, in order:

- SOA: a single record per zone, identified by type alone. It counts as changed only if the primary NS field differs from the target; otherwise the existing serial is left alone so resolvers do not see spurious bumps. A changed SOA is rewritten with a new `YYYYmmddHH` serial.
- NS: there are two at the apex, identified by content (`same_host`: case and a trailing dot do not matter). Any that are missing are inserted, a disabled one is switched on; extras are left alone (they surface in `non_standard_extras`).
- A records: apex, `www`, `mail`, and ns1/ns2 if they are in-zone, via `upsert_single`, when the server's public IPv4 is known; otherwise they stay and a note says so. Reconcile points `mail.<zone>` here also when it names another server, because that is what the mail check asks it for; setting up mail or adding a mailbox leaves such a record alone (`ensure_mail_host_a`).
- AAAA records, and the SPF `ip6:` term of a zone without mail: what the zone's IPv6 choice means (a mail domain's SPF record is written whole further down). A zone that only counts as off keeps what it has (`removes_ipv6`), so `plan_ipv6` only runs when IPv6 is on or the off was stored. Skipped items go to `non_standard_extras` when IPv6 is on, as does a note when IPv6 is on but the server has no IPv6 address to publish (its AAAA and SPF records are then left as they are). For the SPF record of a mail domain that is `SpfIpv6`: `Add` when on, `Remove` when stored off, `Leave` when it only counts as off.
- CAA at the apex (`0 issue "letsencrypt.org"`).
- Mail records, only if this zone has a mail domain configured: `publish_mail_set`.
- Finally every record is walked and anything that does not match a known standard slot (`is_standard_record`) is reported in `non_standard_extras` (content truncated to 80 characters). Informational only; left in the database untouched.

### `mail_domain_exists`

The `mail` database may not exist yet on a fresh install, so any error (unknown database, no row) counts as "no mail domain". The connection is still inside the `pdns` database context after `pdns_conn()`, so the cross-database query needs the explicit `mail.` prefix (`mail.virtual_domains`).

### `read_dkim_pubkey`

Reads `DKIM_DIR/<zone>.default.key` and derives the base64 public key with `openssl rsa -pubout`, dropping the `-----` lines (`pub(crate)`). Errors when the key file is missing or the output is empty.

### `upsert_single`

Upserts a record where (name, type) is unique in the zone: SOA-like, but generalized to A / CAA / MX. Tracks the outcome on the supplied report. A non-CNAME write to a name that is a CNAME is not made and is reported in `non_standard_extras` ("not written: ... is a CNAME"). An active record that is already right is left alone, whatever else is at the name; otherwise a disabled right one is preferred over changing another. Updates reset TTL to 3600 and `disabled` to 0. `updated_label`: the report names the value that was replaced, `A mail.<zone> (was 203.0.113.9)`, so it can be put back.

### `publish_mail_set`, `plan_mx`, `spf_for_server`

The mail records of a zone, written the same way by Reconcile and by setting up mail (`mail.rs`). What the operator put there stays:

- MX: `mail.<zone>` priority 10 is added only when no active MX names another host. When one does, nothing is written and a note says where mail arrives (`MxPlan::Elsewhere`); both side by side gives a note too.
- SPF: an existing record gets this server's `ip4:` (and `ip6:`, see `SpfIpv6`) next to what it has, before `all`; a relay's `include:` and other addresses stay. Only a record in the panel's own form (`written_by_the_panel`) has its old address replaced. One that cannot be read is left with a note. Without a record, `format_spf`.
- DMARC: an existing record stays; otherwise `"v=DMARC1; p=none; rua=mailto:postmaster@<zone>"` at `_dmarc.<zone>`.
- DKIM: `"v=DKIM1; k=rsa; p=<key>"` at `default._domainkey.<zone>` when there is a key.

### `upsert_txt_by_prefix`

`wanted` gets the record there is now and says what it should be; `None` leaves it with a note. Upserts a TXT record identified by its content prefix (e.g. `"v=spf1`, `"v=DMARC1`, `"v=DKIM1`). Lets a zone keep other TXT records on the same name (M365 verification tokens, third-party verification, etc.) without the reconcile clobbering them. Skipped (and reported) when the name is a CNAME.

### `txt_has_prefix`

Does this TXT content start with `prefix`, with or without its opening quote? `mail.rs` matches the same way. Before this, a record stored without quotes got a second SPF record next to it on reconcile, and was replaced in place when the mail domain was created.

### `is_standard_record`

The standard slots: SOA at the apex; NS at the apex naming ns1 or ns2; A/AAAA at the apex, `www`, `mail`, ns1, ns2; CAA at the apex containing `letsencrypt.org`; and with mail, MX at the apex and the SPF, DMARC and DKIM TXT records (by quoted prefix) at their names.

### `delete_zone`

Deletes the zone's records, its IPv6 choice (the `IPV6_META` row in `domainmetadata` goes with it) and the domain row, then `zones_changed`.

### `zones_changed`

PowerDNS learns of a zone added to or removed from its database only when its zone list refreshes (every 5 minutes). Until then a new zone answered REFUSED, and its packet cache kept that answer: a certificate ordered right after Add domain failed its validation, and the zone looked broken. So it runs `pdns_control rediscover` and `pdns_control purge <zone>$`. Best effort: the records are in the database either way.

### `sign_zone`

`pdnsutil secure-zone` then `pdnsutil rectify-zone`.

### `list_records`

`pdnsutil rectify-zone` (run after `load-zone`) inserts "empty non-terminal" rows with NULL type and content so PowerDNS can answer NXDOMAIN vs NODATA correctly. These are not user-managed records, so they are skipped in the SQL filter (`r.type IS NOT NULL`), and type/content are decoded as `Option<String>` so any future NULL does not crash the whole list endpoint (which is what caused the panel's DNS records page to render empty before this fix). Update 2026-05-21 (second iteration): zones imported via `pdnsutil load-zone` from BIND files can also leave NULL in `ttl`, `prio` or `disabled` on real (type IS NOT NULL) records. The mysql_async row decoder still panics on NULL for non-Option columns, so all nullable PowerDNS columns are decoded as `Option<_>` with the panel's insert-convention defaults: ttl 3600, prio 0, disabled 0.

### `create_record` / `create_record_inner`

`create_record_inner` is the programmatic counterpart for in-agent callers.

- Name resolution uses a dot boundary: `fooexample.com` is a label inside `example.com`, not the zone itself. `@` or empty is the apex; a name equal to the zone or ending in `.<zone>` is kept; anything else gets `.<zone>` appended.
- The type is uppercased and checked by `is_valid_rtype`, then `check_cname_rules`.
- The very same record (name, type, content, prio) is not added twice: an RRset holds each record once, and the existing row is returned. This matters because the IPv6 switch adds a site's AAAA with its A record (below), and the panel then puts back the A and the AAAA a replaced site had.
- An A record that sends the name to this server, in a zone with IPv6 on, brings the AAAA that "on" means (`follow_ipv6`). The panel creates a new site's A record here, so the site gets its AAAA whether or not a certificate is ordered (the certificate preflight adds it too). This never fails the record itself; a failure is a warning.

### `update_record`

Validates everything before writing anything: a rejected field must not leave the other fields half-applied. All writes then happen in one transaction.

- A zone without its SOA stops resolving, so an SOA keeps its type and its place at the apex, and nothing else becomes a second SOA. The edit form once had no SOA option and silently saved an SOA as an A record.
- The zone comes from THIS record, so the name is normalised against it (`mail` becomes `mail.example.com`, `@` becomes `example.com`) and a mistyped name cannot move the record into a different zone.
- When the type or name changes, `check_cname_rules` runs for the final name and type, excluding this record.

### `is_valid_zone` / `is_valid_rtype`

`is_valid_zone`: lowercase labels of 1 to 63 characters (alphanumerics and inner hyphens), at least two labels (`pub(crate)`). Allowed record types: A, AAAA, CNAME, MX, TXT, NS, SOA, SRV, CAA, PTR, TLSA.

### ACME pre-flight helpers

These let SSL issuance flows (`sites.rs`, `ssl.rs`) do the right thing before calling Let's Encrypt: (1) if the parent zone is in the panel's PowerDNS, auto-upsert the A/AAAA record for the subdomain so the operator does not have to; (2) verify public DNS for the name actually points at this server, and if not, fail fast with a clear message instead of letting ACME return its generic NXDOMAIN error after a 60s (60-second) wait.

### `find_enclosing_zone`

Finds the longest panel-managed zone that is a suffix of `domain`, walking up one label at a time. For `foo.bar.example.com` it returns `example.com` if that is the only matching zone, or `bar.example.com` if both exist (longest match wins). Returns the zone name and id.

### `point_name_here`

Makes `fqdn` (in `zone`) answer with this server only: one A record with `ipv4`, no CNAME, and the AAAA the zone's IPv6 choice gives it. Used for the panel's hostname, which the operator explicitly wants here. The old path only added an A, so an existing A to another server stayed next to it (two answers, part of the visits going elsewhere) and a CNAME or an old AAAA kept pointing away. `ipv6s` are this server's own IPv6 addresses (merged with `ipv6_facts(...).own()`). With IPv6 on the name gets one AAAA, for the server's address in effect; switched off it keeps none; in a zone that only counts as off its AAAA for this server stays. When IPv6 is on without an address, or off without the operator's say (`removes_ipv6` false), this server's own AAAA records stay and none is added (`keep_own`). Removed records are logged with the reason (IPv6 off for the zone, with a hint to switch it on on the domain's page, or "the panel's name must point here"). Disabled records that are kept are re-enabled. Returns what changed, for the task log.

### `SubdomainRecords` / `ensure_subdomain_records`

`ensure_subdomain_records`: if `domain`'s enclosing zone lives in the panel's PowerDNS database, upsert A/AAAA records pointing at this server. (The doc comment above the enum still described an older bool return: `Ok(true)` when records were written, `Ok(false)` when the zone is external, i.e. caller-managed DNS. The enum replaced it.) `SubdomainRecords` is what it did for a name:

- `Written`.
- `ExternalZone`: no panel-managed zone encloses the name.
- `ZoneApex`: the name is a managed zone's apex (`create_zone` / reconcile own it).
- `NoServerIp`.
- `PointsElsewhere(String)`: an A record already sends the name to other address(es).
- `IsCname`.

A name the operator pointed at another host stays that way, and so do several A records when one of them is this server; an A is only added where there is none. The AAAA is as the zone's IPv6 choice has it: with IPv6 on the name gets one for this server, unless an AAAA of the operator points elsewhere (`plan_name`); with IPv6 off none is added. Nothing is removed here: certificate renewals run this too, and must not change a zone by themselves.

### `dig_public`

Runs `dig +short +time=4 +tries=2 @<resolver> <domain> <rtype>` and returns the parsed answers. It skips the local resolver to avoid a stale NXDOMAIN cache after the user just added a record at their DNS provider. Resolvers are tried in turn: `1.1.1.1`, then `8.8.8.8`, then `9.9.9.9` when the previous returned nothing. Each attempt gets `+tries=2 +time=4` so a single dropped UDP packet does not sink the whole preflight (the old `+tries=1 +time=3` caused false negatives that flipped the row to "failed" and made operators chase ghost DNS problems); this also helps when one resolver still has a stale NXDOMAIN cached from before the zone existed. When the name is a CNAME (e.g. `www -> apex`), `dig +short A` returns the CNAME target first, then the final A, so answers are filtered to the requested IP family; otherwise the error log would show nonsense like `A=["example.com", "203.0.113.10"]` and the operator could not tell why preflight failed.

### `verify_public_dns` / `check_public_dns`

`verify_public_dns` verifies that public DNS for `domain` resolves to one of this server's IPs, returning a human-readable error suitable for the task log if the lookup fails or the records point elsewhere (`pub(crate)`). `check_public_dns` is the same plus a warning for the task log when the name reaches this server but something about its records can still make the certificate order fail. Expected IPv6 is the address in effect, else the published one.

### `ipv6_reaching`

Every IPv6 address a name may carry and still reach this server: the one records get first (the preflight suggests it), the ones on its interfaces (nginx listens on all of them), the one chosen, and the panel hostname's AAAA. Deduplicated, in that order.

### `judge_public_dns`

What the certificate preflight makes of a name's public A and AAAA records.

- Err: the name does not reach this server (no A or AAAA at all, or none of them is one of this server's addresses).
- Ok(Some(warning)): it does, but an AAAA record points somewhere else. Let's Encrypt validates over IPv6 first when a name has an AAAA and only falls back to IPv4 when nothing answers there, so with another machine at that address the order fails although the A record is right. Only a warning, not a refusal: with a dead address behind the AAAA the order does succeed over IPv4, and certificates that renew that way today must keep renewing. The warning suggests removing that AAAA or pointing it at this server's first IPv6.
- Ok(None): fine.

`own_v4` is every IPv4 address that reaches this server (`Ipv4Facts::reaching`), `expected_v4` the one the panel writes into records. Only `expected_v4` used to pass, and it was the panel hostname's address even with a proxy in front of the panel: a name pointing straight at this server was refused.

### `is_own_address`

Is this A or AAAA content one of this server's addresses?

### `cleanup_subdomain_records`

Symmetric to `ensure_subdomain_records`. When a site is deleted and the parent zone is panel-managed, the auto-created A/AAAA records are dropped so the public record disappears too; otherwise nslookup keeps returning a stale IP for a hostname that no longer routes anywhere on this VPS.

- Never deletes the apex (some other site or feature may still need it) and never touches records when the parent zone is external. Returns the number of rows removed (0 when nothing matched, which is a no-op success).
- Only records that point at this server go. `ensure_subdomain_records` leaves a name alone that the operator pointed at another host; deleting the leftover site here used to remove that A record too and take the other host's name out of DNS. "This server" includes the address the panel hostname resolves to when that is not this server's own: records written before the two were told apart carry it (`ipv4_facts(...).reaching()`, `ipv6_reaching`).
- MX-target guard: if any MX record in the same zone has this hostname as its content (e.g. zone `foo.com` has `MX 10 mail.foo.com` and the caller is cleaning up `mail.foo.com`), the deletion is skipped entirely (logged at info). Without this, deleting a site that happens to share the name of an active mail tenant's MX target (the `mail.foo.com` to port 8082 Roundcube experiment pattern) would silently wipe the A record the MX relies on, breaking mail delivery for an unrelated feature. PowerDNS stores MX content as the bare target hostname (priority lives in the `prio` column), so direct equality is the right check.

### `preflight_acme_dns`

One-call orchestrator for SSL issuance paths: auto-create records when the panel owns DNS (`ensure_subdomain_records`, each outcome logged to the task as a `preflight:` line; a write error is only a warning), then verify public DNS regardless (`check_public_dns`; an Err fails the preflight, a warning is logged).

### IPv6 per zone (model)

Each zone has IPv6 on or off. On: the apex, `www`, the name servers in the zone, `mail.<zone>` and every name an A record sends to this server have an AAAA for the server's IPv6 address, and the zone's SPF record has its `ip6:` term. Off: no AAAA of the zone names this server and the SPF record has no `ip6:` term for it. An AAAA that points elsewhere is the operator's and is never touched, and only this server's `ip6:` term comes and goes: the rest of an SPF record stays as the operator wrote it.

### `IPV6_META`

`"X-VPS-PANEL-IPV6"`: the `domainmetadata` kind that holds a zone's IPv6 choice, `on` or `off`. PowerDNS leaves kinds that start with `X-` to whoever writes them. The choice lives with the zone: in the same database and transaction as its records, readable without the panel, and gone with the zone.

### `SET_ADDRESS`

What to tell the operator when there is no IPv6 address to publish: "Choose this server's IPv6 address under Settings > DNS & SSL > IPv6." (`pub(crate)`).

### `ZoneRec`

One record of a zone, as the IPv6 planning reads it. Names lowercase, without the trailing dot.

### `OwnAddrs`

This server's addresses, as the record writers need them:

- `v4`: the IPv4 address A records get (`server_ip::resolve_ipv4`).
- `v6`: the IPv6 address AAAA records and `ip6:` get (`server_ip::Ipv6Facts::address`).
- `own_v6`: every IPv6 address of this server (`Ipv6Facts::own`).
- `own_v4`: every IPv4 address of this server; an A record with one of these points here.

### `Ipv6Record`

One record IPv6 on means for a zone, and whether it is there now (`present`). `rtype` serializes as `type`.

### `Ipv6Plan`

What switching a zone's IPv6 on or off changes (`plan_ipv6`):

- `add`: names that get an AAAA for the server's address.
- `update`: AAAA records of this server set to the address and enabled: (id, name).
- `remove`: AAAA records of this server taken out: (id, name, content).
- `spf`: SPF records rewritten: (id, new content).
- `unchanged`: names whose AAAA is right already.
- `skipped`: names IPv6 on leaves alone, and why, as sentences.
- `records`: what IPv6 on means for the zone, and whether each record is there.

### `same_ip` / `is_own_ip`

Compare addresses by parsed value (so different spellings of one IPv6 address match).

### `ipv6_enabled`

Does the zone have IPv6 on? A stored choice decides. A zone without one (every zone from before the choice existed) counts as on when an enabled AAAA at its apex names this server, so that it keeps what it has (`pub(crate)`).

### `ipv6_names`

The names IPv6 on gives an AAAA: every name an enabled A record sends to this server (the apex, `www`, `mail.<zone>` and the name servers as `create_zone` writes them, sites, apps, the panel hostname), `mail.<zone>` of a mail domain, and every name with an AAAA for this server already. A name with no A record at all gets none: it would exist over IPv6 only. On a server without IPv4 the apex, `www` and the name servers in the zone count all the same.

### `plan_name`

What IPv6 on means for one name: one AAAA for `target`, enabled. Left alone: a CNAME, a name whose A records send it elsewhere (recorded in `skipped`), and a name with an AAAA that points elsewhere and none for this server (two answers would send part of the visits to the wrong machine; recorded in `skipped`). Of this server's AAAA records at the name, one is kept (preferring one already equal to the target and enabled) and either counted unchanged or updated; the rest are removed. With none, the name goes to `add` (`pub(crate)`).

### `plan_ipv6`

What switching the zone's IPv6 on or off changes, from its records as they are. `records` of the plan always says what "on" means, for the panel. With no IPv6 address to name, `records` lists this server's AAAA records there are. The `spf` flag says whether also to edit the `ip6:` term of the apex SPF record (reconcile writes a mail domain's SPF record whole instead). For each apex SPF record: what "on" means for it is shown as a TXT `Ipv6Record` (once), a record that cannot be read is listed in `skipped` ("its ip6: term is not changed"), and the new content is `spf_with_ip6` when on or `spf_without_ip6` when off, pushed to `plan.spf` only when `spf` is set and the content changes. On: the add/update/remove/unchanged of the per-name plans. Off: every AAAA of this server is removed (`pub(crate)`).

### `txt_text` / `txt_content`

`txt_text`: a TXT record's text, its quoted strings put together (as receivers read a record longer than 255 bytes), or the content as it is when it is not quoted; and whether it was quoted. None for content with escapes (or stray quotes in unquoted content), which is left alone. `txt_content`: TXT content for `text`, quoted in strings of at most 255 bytes when the record was quoted (split on character boundaries); as it is otherwise.

### `spf_unqualified`

Strips the SPF qualifier (`+`, `-`, `~`, `?`) and returns the rest of a term.

### `own_ip6_term`

An `ip6:` term that names exactly one of `own` and lets it send: `ip6:a`, `+ip6:a`, `ip6:a/128` (prefix matched case-insensitively). A range, or a term that refuses the address (`-`, `~`, `?`), is the operator's.

### `spf_with_ip6`

The SPF record with `ip6:<target>` in it, and no other `ip6:` term for an address of this server (`own`). The term goes where the one it replaces was, else after the last `ip4:` or `ip6:` term, and before `all`; never before `v=spf1` (position at least 1). Everything else stays as it is. None when the record cannot be read (`pub(crate)`).

### `spf_without_ip6` / `spf_names_ip6`

`spf_without_ip6`: the SPF record without an `ip6:` term for any address of this server; None when the record cannot be read; the content unchanged when nothing was removed. `spf_names_ip6`: does the SPF record let `addr` send by an `ip6:` term of its own? (Both `pub(crate)`.)

### `zone_records`

The A, AAAA, CNAME and TXT records of a zone as `ZoneRec`s. NULL columns are decoded as options, for the same reason as in `list_records` (`pub(crate)`).

### `parse_choice` / `stored_ipv6` / `store_ipv6`

The stored choice is `on` or `off` in `domainmetadata` under `IPV6_META`; anything else reads as no choice. `stored_ipv6` returns the latest row's choice, None when the zone has none. `store_ipv6` replaces the rows with one.

### `zone_ipv6_on`

Is IPv6 on for this zone (`ipv6_enabled`), and the stored choice.

### `removes_ipv6`

A writer that is not the switch itself removes IPv6 records only from a zone switched off by the operator (`stored == Some(false)`). A zone that merely counts as off (no stored choice, no AAAA at its apex) keeps what it has: the update must not change existing zones, and a mail domain whose SPF record lost its `ip6:` term this way would keep sending over IPv6 until the mail routing is built again, and fail SPF meanwhile.

### `apply_ipv6`

Applies an `Ipv6Plan`: deletes `remove`, then with a target address sets `update` rows to it (enabled) and inserts `add` AAAA records, then rewrites the `spf` records.

### `mail_host_ipv6`

`mail.<zone>`'s AAAA as IPv6 on or off has it, for a mail domain's records (`mail.rs`): on gives it the one for this server (`plan_name`; nothing without an address), off takes this server's away.

### `follow_ipv6`

After an A record for `name` was created: when it points at this server and the zone has IPv6 on (and the server has an IPv6 address), the name gets its AAAA (`plan_name`).

### `own_addrs` / `own_addrs_from`

This server's addresses, for the record writers, from `server_ip::ipv6_facts` and `ipv4_facts`. `own_v4` is the interface addresses plus the address in effect. `own_addrs_moving` adds the address the records may still carry from before a change of the server's IPv6 address (the setting `ipv6.address_in_dns`), so Reconcile and the IPv6 switch replace it too.

### `own_ipv6s_quick`

This server's IPv6 addresses without looking the panel hostname up (interfaces plus the setting only): enough to tell which zones have IPv6 on.

### `ZoneIpv6` / `ipv6_states_on`

`ZoneIpv6` is one zone's IPv6, for lists and counts: `enabled`, `stored`, and `own_aaaa` (it has an AAAA record that names this server). `ipv6_states_on` computes every zone's IPv6 state in three queries (domains, the `IPV6_META` metadata, all AAAA records); the last metadata row per zone wins.

### `pdns_existing` / `zone_ipv6_states`

`pdns_existing`: a connection to the pdns database that never creates it; None on a server where it does not exist yet. `zone_ipv6_states`: every zone's IPv6 state; empty without a pdns database.

### `any_aaaa_for`

Is there an enabled AAAA for one of `addrs` in any zone? For the one-time step at start (`ipv6.rs`). None when that cannot be told (MariaDB is not reachable). No pdns database, or no `records` table (MariaDB error 1146), means no zones: `Some(false)`.

### `zones_stored_off`

The zones whose stored choice is IPv6 off (last row per zone). Outgoing mail holds their mail domains to IPv4 at once (`mail_ip.rs`), without waiting for public DNS to show their SPF record without `ip6:`.

### `ZoneIpv6View` / `domain_id_of` / `in_zone_ns`

`ZoneIpv6View` is one zone's IPv6, for its page: `zone`, `enabled`, `has_mail`, `in_zone_ns` (the name servers of the zone that are in it) and `plan` (what on means for the zone). `in_zone_ns` returns the pair's hosts that live inside the zone, deduplicated.

### `zone_ipv6_view`

Builds `ZoneIpv6View` with the plan for "on" (`plan_ipv6(..., on = true, spf = true)`) so the page can show what on means.

### `set_zone_ipv6`

Switches the zone's IPv6 on or off: its records change (`plan_ipv6` with `spf = true`, `apply_ipv6`) and the choice is stored, in one transaction. Like every other record change here, nothing else happens to the zone (no SOA serial bump, no rectify). Returns the plan.

### `move_zones_ipv6`

Gives the zones in `zones` (those with IPv6 on) what on means for `own.v6`, in one transaction: their AAAA records and `ip6:` terms for the old address (which `own.own_v6` holds) move to the new one, and each is stored as on. `write` runs before the commit, and nothing is changed when it fails; `unwrite` takes it back when the commit itself fails. Returns how many zones changed. Unknown zones are skipped.

### Tests (`tests`)

Fixtures: `V4` `198.51.100.127`, `V6` `2001:db8:1::1`, `V6B` `2001:db8:1::2` (another address of this server), `FOREIGN6` `2001:db8:ffff::1`; `own()` builds `OwnAddrs` from them; `zone(extra, with_v6, spf)` is a zone as `create_zone` writes it (A for apex, www, mail, ns1, ns2, optional AAAA and SPF, plus a `google-site-verification` TXT) with extra (name, type, content) rows.

- `the_cert_preflight_wants_the_name_here_and_warns_about_a_stray_aaaa`: any address of this server will do (nginx listens on all of them); no records and records elsewhere are errors; a right A with an old AAAA pointing at another machine is a warning that names the AAAA and suggests this server's address.
- `the_cert_preflight_takes_every_address_that_reaches_this_server`: the panel hostname is behind a proxy (`104.16.1.1`) while the server's own address is `198.51.100.127` with a second one next to it. A name pointing straight at this server was refused while only the panel hostname's address counted; now it passes, as does a second own address, and a name behind the same proxy as the panel passed before and still does. Refusals name the expected address.
- `only_records_that_point_here_are_this_servers`: `is_own_address` matches any spelling of own addresses and nothing else.
- `spf_names_each_address_the_server_has`: `format_spf` output with IPv4 only, both, and neither.
- `a_txt_record_is_recognised_with_or_without_its_quote`.
- `a_zone_without_a_stored_choice_keeps_what_its_apex_has`: a zone from before the choice existed, written while IPv6 was published, counts as on; without IPv6 records or with a foreign AAAA at the apex it is off; another address of this server counts in any spelling; only the apex decides and a disabled record does not count; a stored choice wins either way; when the interfaces could not be read (empty own list) it is off, and then nothing is ours to remove.
- `on_gives_the_standard_names_the_name_servers_and_every_site_here_an_aaaa`: the standard names plus every name an A sends here get an AAAA, in order; what on means, for the panel (`records`), is the same names, none there yet; a name pointing elsewhere over IPv4 is not even a candidate; a CNAME is left alone silently; name servers in another zone get nothing here (with a shared `ns1.example.net` pair), while `ns1.example.com` is still listed because it has its A here; www pointing elsewhere gets no AAAA, nor does a name with no A record at all (it would exist over IPv6 only); a mail host whose A points elsewhere is said so in `skipped`; on a server without IPv4 the apex, www and the name servers count all the same; a zone that has it all already changes nothing.
- `mail_host_follows_the_mail_records`: no A for `mail.<zone>` and no mail domain means no AAAA; a mail domain gives `mail.<zone>` its AAAA.
- `an_aaaa_that_points_elsewhere_is_never_touched`: www keeps the operator's AAAA and gets none of ours next to it (and is not in `records`); where ours sits next to theirs (`api`), ours is moved to the address and theirs stays; off removes only ours.
- `off_removes_every_aaaa_of_this_server_and_nothing_else`: the panel is still told what on would mean; off with no address in effect still knows this server's addresses; on with no address there is nothing to do (an empty plan), and what is there is listed.
- `duplicates_and_disabled_records_of_this_server_end_up_as_one`: at the apex `V6` (the target) is already there, so the second own address `V6B` next to it goes (`remove`); www's disabled own AAAA is switched on again (`update`) and is listed in `records` as not present.
- `only_this_servers_ip6_term_comes_and_goes_in_a_hand_edited_spf_record`: on and off round-trip the panel's own record and a hand-edited one (softfail, include, another IPv6 range, an `exp=` modifier); twice on or twice off changes nothing more; without quotes and without any ip term the term goes before `all`; without `all` at the end; the other address of this server is replaced in place and a `/128` counts as it; a term that refuses the address or names a range is the operator's; a record split into strings is read whole and written back in strings of at most 255 bytes; escapes are not guessed at (None).
- `only_a_zone_switched_off_loses_records_to_writers_other_than_the_switch`: `removes_ipv6` only for a stored off (a zone that only counts as off, with no stored choice, keeps what it has, as does one stored on); `spf_for_server` keeps or removes this server's `ip6:` term in any spelling, and never touches a range.
- `the_spf_record_follows_on_and_off_and_reconcile_can_leave_it_alone`: on adds the term and shows the TXT as not present; the verification TXT next to it is not touched; with `spf = false` (reconcile writes a mail domain's record whole) no edit is planned; off restores the hand-written record; no SPF record means none is made.
- `a_new_address_moves_the_records_of_a_zone_that_has_ipv6_on`: a zone naming the old address (`V6B`) counts as on; its AAAA records and SPF term move to the new address, and names without an AAAA yet get one.

### Tests (`ns_pair_tests`)

- `a_stored_pair_is_shared_mode_and_needs_no_glue_in_other_zones`: shared mode, no glue in another zone, and the exact two notes.
- `the_shared_pairs_own_domain_needs_its_glue`: the pair's own zone gets two glue hosts.
- `without_a_pair_each_zone_gets_its_own_names_and_glue`: per-zone names, glue with IPv4 and IPv6, and the exact registrar notes.
- `a_zone_with_ipv6_off_gets_no_ipv6_glue`.
- `per_zone_mode_without_a_zone_names_no_pair`.
- `a_zone_not_hosted_here_or_serving_other_names_is_pointed_out`.
- `glue_without_a_known_address_says_so`.

## `agent/src/handlers/dns_check.rs`

The public delegation check for a domain (`public_check`): does the registry delegate it to this server's name servers, do public resolvers agree, and do those name servers answer with this server's SOA serial. This file carried no source comments; the points below are read from the code so the section is not empty.

- Limits: `CHECK_DEADLINE` 22 s for the whole check (past it the answer says the check took too long and to try again in a minute), `DIG_TIMEOUT` 4 s per direct query, at most `MAX_HOSTS` 4 name servers asked, `MAX_ADDRESSES` 2 addresses per name server, `MAX_PARENT_SERVERS` 3 registry servers tried. `NO_DIG` is the message when `dig` is missing (`apt install bind9-dnsutils`).
- `RegistryView` serializes untagged: `{ "ns": [...] }` when listed, `{ "error": "..." }` when unreadable. `PublicView.error` is omitted when None; `NsAnswer.note` likewise.
- `registry_view` finds the parent zone's servers by walking `parents(domain)` upward (e.g. `shop.example.co.uk` gives `example.co.uk`, `co.uk`, `uk`), then asks up to three of them with a public address, non-recursively (`ask_parent`, `parse_authority_ns` reads NS lines for the domain from the answer and authority sections, deduplicated and lowercased).
- `ask_name_server` refuses to look up a host that is not a valid zone name (so a name that could pass as a `dig` option or argument is never used) and only queries addresses `may_ask` allows: this server's own addresses or public ones (`is_public_v4`: not private per `server_ip::is_private_v4` and below 224; `is_public_v6`: in `2000::/3`).
- `judge` decides `status`: `failed` (nothing delegated, not hosted here, or no name server answered), `elsewhere` (registry or public resolvers name other servers), `pending` (registry is right but public resolvers do not show it yet or still show the old names; "clears within 48 hours"), or `ok`. An unreadable registry falls back to what public resolvers report. `delegated_here` needs the registry's list to equal the expected pair; `serial_matches` needs every answering name server to return the local SOA serial; a mismatching server is pointed out.
- Tests pin the authority-section parsing, that option-like or malformed host names are never looked up, the parent walk, which addresses may be asked, each verdict path with its exact notes, and the JSON shape of the answer.
