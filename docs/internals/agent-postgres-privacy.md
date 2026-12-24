# Agent: PostgreSQL and privacy handlers

This is the per-file reference for `agent/src/handlers/postgres.rs`, `agent/src/handlers/privacy.rs` and `agent/src/handlers/privacy_subject.rs`. It holds what the source comments of these files used to say (the source carries no comments any more), anchored to the symbol each fact belongs to. `docs/INTERNALS.md` is the overview; read it first for how these handlers fit into the agent and the panel.

## `agent/src/handlers/postgres.rs`

PostgreSQL management for the panel's databases page: login roles, databases, grants, and the per-database pgvector extension. Every operation shells out to `psql` as the `postgres` OS user (see "psql plumbing" below).

### Request and response types

- `CreateRole`
  - `user`: the role name.
  - `password`: optional. Omitted means a server-generated random password (see `password_or_random`).
  - `superuser`: when true the role is created with the SUPERUSER attribute. `#[serde(default)]`, so the default is false: operators creating an app user almost never want this.
- `CreateDatabase`
  - `owner`: optional role to set as the database owner. Recommended: without it the database is owned by `postgres` and the application role cannot create tables in it without extra grants. Omitted means the owner defaults to `postgres`.
- `UpdateDatabase`
  - `new_name`: new database name. When present and different from the current name the database is renamed. Omitted or empty means the name is unchanged.
  - `owner`: new owner role. When present and non-empty the database-level owner is changed (`ALTER DATABASE ... OWNER TO`). Database level only: existing tables keep their owner, matching pgAdmin's "Properties -> owner".
- `Grant`
  - `privileges`: one of the keys allowed by `is_valid_priv`. Defaults (through `default_priv`) to `"ALL PRIVILEGES"`, for parity with the MariaDB endpoint.
- `RoleRow`
  - `superuser`: true when the role has the SUPERUSER attribute. Surfaced so the UI can mark admin roles, similar to the `sudo` flag on system users.
- `DatabaseRow`: `name`, `owner`.
- `CreateRoleResp`: `user`, `initial_password`.
- `PgvectorReq`
  - `database`: the database to enable or disable the `vector` extension on. `CREATE/DROP EXTENSION` is per database, so this targets one database at a time.
- `PgvectorStatus`
  - `available`: true when the pgvector package is installed on the server (the `vector.control` file exists). When false the UI disables the per-database control and points the operator at the install card.
  - `enabled`: names of the databases that currently have the `vector` extension enabled.
- `SetRolePassword`
  - `password`: omitted means a server-generated random password.
- `SetRolePasswordResp`: `user`, `password`.

### Reserved names: `RESERVED_USERS`, `RESERVED_DBS`, `is_reserved_user`, `is_reserved_db`

The agent refuses to create, drop, or grant against PostgreSQL's built-in roles and system databases.

- `RESERVED_USERS`: `""`, `"postgres"`, `"rdsadmin"`. `rdsadmin` is the RDS-style hosted-Postgres superuser; harmless to block.
- `RESERVED_DBS`: `"postgres"`, `"template0"`, `"template1"`.
- `is_reserved_user`: case-insensitive match against `RESERVED_USERS`, plus any name starting with `pg_`. `pg_*` is the prefix Postgres reserves for its own roles (`pg_monitor`, `pg_read_all_settings`, ...); a prefix check covers them so every version's list does not have to be enumerated.
- `is_reserved_db`: case-insensitive match against `RESERVED_DBS`.

Both are `pub(crate)`, used elsewhere in the agent too.

### psql plumbing: `psql_exec`, `psql_query`, `psql_exec_on_db`, `psql_query_on_db`

- All operations run through `sudo -u postgres psql` using Unix peer authentication. That is the default `pg_hba.conf` on a fresh Debian install; no password is needed since the agent runs as root.
- SQL is always passed on stdin (`exec::run_with_input`); a shell command line is never built from operator input. Combined with strict identifier validation (`validate_ident`) and double-quote wrapping of identifiers, that closes the obvious injection paths.
- `-X` skips the user's `.psqlrc` (forensic safety and reproducibility). `-v ON_ERROR_STOP=1` makes the process exit non-zero on the first error instead of silently continuing past it.
- `psql_exec(sql)`: runs SQL against the default `postgres` database, output ignored.
- `psql_query(sql)`: runs a SELECT and returns its stdout. `-tA` gives tuple-only output without column headers, `-F <tab>` sets the field separator so rows are parsed with `split('\t')`.
- `psql_exec_on_db(db, sql)`: like `psql_exec`, but connects to a specific database (`-d <db>`) instead of the default `postgres` database. Needed for per-database operations such as `CREATE EXTENSION`. `db` is passed as its own argv element (never interpolated into SQL), so it cannot smuggle SQL; callers still validate it.
- `psql_query_on_db(db, sql)`: `psql_query` against a specific database (`-d <db>`), same parsing conventions (`-tA`, tab field separator).

### `list_users`

`pg_roles` surfaces every login and non-login role. The query filters to login roles (`rolcanlogin`) because the panel only manages "users" in the app-level sense; pure group roles are not useful to expose. Query: `SELECT rolname, rolsuper FROM pg_roles WHERE rolcanlogin ORDER BY rolname`. Reserved roles are skipped. psql renders a bool as `t` / `f` with `-tA`, so `superuser` is `rolsuper == "t"` (case-insensitive).

### `list_databases`

`pg_database` is the canonical list. It is joined with `pg_authid` (visible to the postgres superuser) to get the owner role name instead of an OID. Templates (`datistemplate`) and reserved databases are left out.

### `create_role`

Validates the name, refuses reserved roles ("is a reserved system role - pick a different name"), takes `password_or_random`, and runs `CREATE ROLE "<user>" LOGIN [SUPERUSER] PASSWORD '<escaped>';`. Answers the user and the initial password.

### `set_role_password`

Same checks; `ALTER ROLE "<user>" WITH PASSWORD '<escaped>';` with `password_or_random`. Answers the user and the password that was set.

### `create_database`

- Owner is optional but recommended: a database owned by `postgres` means an application role cannot create tables in it without an extra schema-level grant. If the operator passes an owner it is set at creation (`OWNER "<owner>"`); otherwise the database ends up owned by `postgres` and a follow-up grant is needed. A blank owner (after trim) counts as none; a reserved owner is refused.
- Reads `pg_encoding_to_char(encoding)` of `template1` first; when it is not `UTF8` it logs (info) that the database is created from template0 with locale C.UTF-8, then runs `create_database_sql`.
- The answer's `owner` is the requested owner or `"postgres"`.

### `create_database_sql`

Builds `CREATE DATABASE` for a UTF8 database. A cluster made while the server's locale was C or POSIX has an SQL_ASCII `template1`, and a copy of it cannot be given another encoding ("new encoding (UTF8) is incompatible with the encoding of the template database"): every create failed there. `template0` can, but its locale has to fit UTF8 as well, so it is named: `C.UTF-8`, which glibc always has. Consequences and choices:

- `template1` encoding `UTF8`: `CREATE DATABASE "<name>"<owner> ENCODING 'UTF8' TEMPLATE template1;`.
- Anything else (including an empty answer when there is no template1): `... ENCODING 'UTF8' LC_COLLATE 'C.UTF-8' LC_CTYPE 'C.UTF-8' TEMPLATE template0;`.
- Extensions the operator put into template1 are not in a database made from template0.
- `LC_COLLATE` / `LC_CTYPE` are used, not `LOCALE`, which only PostgreSQL 13 and later know.

### `update_database`

- Refuses reserved databases ("refusing to modify"), a reserved new name, and a reserved owner.
- Builds the statement list with the rename FIRST, then sets the owner on the resulting name: a rename blocked by active connections aborts (under `ON_ERROR_STOP`) before any owner change lands, so the operation never leaves a half-applied owner on the old name.
- Both run in one transaction (`BEGIN; ... COMMIT;`): an owner that no longer exists used to leave the database renamed under an error, and the next save then failed on the old name.
- When nothing changed (empty request, or `new_name` equal to the current name) there is no SQL to run; it is treated as a successful no-op so the UI can save without a diff without surfacing a spurious error.

### `grant`

Validates both identifiers, refuses reserved role and database, and refuses any privileges string outside `is_valid_priv` ("invalid privileges spec").

The PostgreSQL permission model is more layered than MariaDB's:

1. GRANT on the database (CREATE / CONNECT / TEMP).
2. GRANT on the schema (USAGE / CREATE; needed to create tables).
3. GRANT on objects (tables / sequences / functions), for existing ones.
4. ALTER DEFAULT PRIVILEGES, for future objects.

Doing only (1) is the trap operators hit: GRANT ALL on the database does not let the user create tables, because tables live in schemas (default `public`) which the database grant does not cover. The handler does (1) and (2) so the panel grant matches operator expectation; for ALL PRIVILEGES it also does (3) and (4) so existing and future tables are reachable. Operators can use psql for finer grants. The schema and object grants run inside the target database via `\connect "<db>"`, since they are per database.

Database-level privileges are only CONNECT / CREATE / TEMPORARY; SELECT / INSERT / UPDATE / DELETE apply to tables. Those options used to be sent as `GRANT SELECT ON DATABASE`, which Postgres rejects, so they always failed. Now:

- The requested string is split on `,`. Table privileges (`SELECT`, `INSERT`, `UPDATE`, `DELETE`) and database privileges (`CONNECT`, `TEMPORARY`, `CREATE`) are separated; when any table privilege is present, `CONNECT` is added to the database privileges.
- Database grant: `ALL PRIVILEGES` for all, else the database privileges joined (skipped when empty).
- Schema `public`: `ALL PRIVILEGES` for all, else `USAGE`.
- ALL: `ALL PRIVILEGES ON ALL TABLES` and `ON ALL SEQUENCES IN SCHEMA public`, plus `default_privileges("ALL", "TABLES")` and `("ALL", "SEQUENCES")`.
- Table privileges: `GRANT <list> ON ALL TABLES IN SCHEMA public` plus default privileges for TABLES. With INSERT, also `GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public` plus default privileges for SEQUENCES, because serial / identity columns draw from sequences.

### `default_privileges`

Returns `ALTER DEFAULT PRIVILEGES` for what is made in schema `public` later, run inside the target database. Without `FOR ROLE` it covers only objects the role running it (`postgres`) creates. An app's tables are made by the database's owner, so a table added after the grant stayed out of reach of the granted role ("permission denied for table"); the second statement covers the owner. It is a `SELECT format('ALTER DEFAULT PRIVILEGES FOR ROLE %I IN SCHEMA public GRANT ... TO "<user>"', r.rolname) FROM pg_database d JOIN pg_roles r ON r.oid = d.datdba WHERE d.datname = current_database() AND r.rolname NOT IN (current_user, '<user>') \gexec`: psql runs each row as a statement, so one statement for the owner, none when postgres or the granted role itself owns the database.

### `delete_role`

- REASSIGN OWNED first: Postgres refuses DROP ROLE while the role still owns objects (tables, sequences, schemas) anywhere. Ownership goes to `postgres` so the drop succeeds; the operator can re-own afterwards if needed. DROP OWNED clears default-privilege grants the role held.
- REASSIGN OWNED / DROP OWNED act only on the database they run in. Run only in `postgres`, they left the role owning objects in its app database, so DROP ROLE failed for exactly the roles apps use. They now run (via `psql_exec_on_db`) in every database that accepts connections (`datallowconn AND NOT datistemplate`).
- A role that does not exist (checked first in `pg_roles`) is a successful no-op. Finally `DROP ROLE IF EXISTS`.

### `delete_database`

`DROP DATABASE IF EXISTS "<name>" WITH (FORCE);`. `WITH (FORCE)` terminates active connections so the drop does not fail with "database is being accessed by other users" when a stray psql shell or app is still attached. Available since Postgres 13; Debian stable ships 13 or later, so it is safe to assume.

### pgvector: `enable_pgvector`, `disable_pgvector`, `pgvector_status`

pgvector is two layers: the system package (installed once per server from the Quick Install strip) and a per-database `CREATE EXTENSION vector`. These handlers cover the per-database layer plus a status probe the databases page uses to render each row's Enable / Enabled control.

- `enable_pgvector`: `CREATE EXTENSION IF NOT EXISTS vector;` in the target database. IF NOT EXISTS makes re-enabling a no-op success. It fails cleanly with "could not open extension control file" when the package is not installed yet; the panel maps that to a friendly "install pgvector first" message.
- `disable_pgvector`: `DROP EXTENSION IF EXISTS vector;`, with no CASCADE on purpose: if tables still use vector columns the DROP fails with a dependency error the UI surfaces, instead of silently destroying those columns and their data.
- `pgvector_status`: `available` reuses the same control-file scan the Quick Install card uses (`crate::handlers::quick_install::pg_extension_available("vector")`), so "available" here and the card's "installed" badge can never disagree. When not available, `enabled` is empty. Otherwise each managed database is probed, because extensions are per-database catalog entries; the database set is the one the page lists (non-template, non-reserved). The per-database probe (`SELECT 1 FROM pg_extension WHERE extname='vector'`) skips a database on any error (for example one that refuses the connection) rather than failing the whole status call.

### `validate_ident`

Conservative: unquoted Postgres identifiers, ASCII only, starting with a letter or underscore, regex `^[A-Za-z_][A-Za-z0-9_]{0,62}$` (at most 63 characters). Anything outside this would need proper double-quote escaping of the input, which is not done since the panel UI only exposes a normal text input.

### `is_valid_priv`

Mirrors the MariaDB endpoint's allowlist (with the synonyms that make sense in Postgres). Anything outside it is rejected so a typoed privilege cannot smuggle additional SQL through the `format!`. Allowed exactly: `ALL PRIVILEGES`, `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `CONNECT`, `TEMPORARY`, `CREATE`, `SELECT, INSERT, UPDATE, DELETE`.

### `escape_string`

SQL string literal escape: doubles single quotes. Backslashes need no escaping in `standard_conforming_strings` mode (the default since Postgres 9.1), which every supported Debian release ships with.

### `password_or_random`, `random_password`

`password_or_random` returns the caller's password or a generated one. An empty string counts as none: `PASSWORD ''` leaves the role without a password (it cannot log in with one) while the response said the password was `""`. `random_password` is 24 random bytes, base64 URL-safe without padding.

### Tests

- `default_privileges_cover_postgres_and_the_database_owner`: the first line is the plain `ALTER DEFAULT PRIVILEGES IN SCHEMA public ...`; the second is the `format(...) ... \gexec` query, which psql runs once per row: one statement for the owner, none when postgres or the granted role owns the database. Exactly two lines, ending in a newline.
- `a_database_on_a_non_utf8_cluster_is_made_from_template0`: UTF8 uses template1 (with the owner clause); `SQL_ASCII`, `LATIN1` and an empty encoding (no template1 at all, the query came back empty) all use the template0 / C.UTF-8 form.
- `an_empty_password_is_replaced_by_a_generated_one`: a given password is kept; `Some("")` and `None` both give a generated one (at least 24 characters).

## `agent/src/handlers/privacy.rs`

Settings > Privacy, the system side: what nginx writes into its access log (masked visitor addresses, no query strings) and for how long logs with personal data are kept (the journal, nginx's rotated files, and the text files rsyslog, ufw and fail2ban keep next to the journal).

- The panel stores the settings in `panel.db` and calls `POST /privacy/apply`; the agent applies them again when it starts and once a day.
- With every setting at its default nothing here writes anything: nginx, journald and logrotate are exactly as the system set them up, and a setting that is switched off again takes out what it put in.
- `GET /privacy/status` reads the system (nginx's own dump of its configuration, journald's merged configuration, the files on disk); it does not repeat the settings.

### `DAY`, `APPLY_LOCK`

`DAY` is `86_400` seconds. `APPLY_LOCK` (a `tokio::sync::Mutex<()>`) allows one apply at a time: the start-up run and the panel's can meet.

### `Settings`, `parse_settings`, `read_settings`

- `Settings` holds the three settings the agent acts on; `Default` is today's behaviour (nothing changed).
  - `mask_ip`: `privacy.log_ip = masked`.
  - `strip_query`: `privacy.log_query = strip`.
  - `retention_days`: `privacy.retention_days`, valid range `7..=3650`.
- `parse_settings`: a value that is not one of the documented ones counts as the default: the panel checks what it saves, but not a row something else wrote. Values are trimmed; `masked` and `strip` are matched case-sensitively; retention must parse as `u32` and lie in `7..=3650`.
- `read_settings`: reads the `settings` table (`key`, `value`) of `panel.db`. A database the panel has not set up yet (no `settings` table in `sqlite_master`) holds no settings, so the default is returned.

### `mask_ip`

The masked form of an address, the same everywhere: nginx's access log (through `nginx::ADDR_MAP`), the panel, and the personal-data tools. IPv4 with the last octet zeroed; IPv6 with its last five groups zeroed, written the shortest way (`2001:db8:85a3:8d3::7` is `2001:db8:85a3::`, `2001:db8::1` is `2001:db8::`, `::ffff:203.0.113.87` is `::`). `None` for anything that is not one address. The function carries `#[cfg_attr(not(test), allow(dead_code))]`: it is the definition `nginx::ADDR_MAP` is tested against, so it may be unused outside tests.

### `PrivacyPart`, `PrivacyStatus`, `Failures`

- `PrivacyPart`: `id`, `label`; `wanted` is what the settings ask for; `actual` is what the system does now; `ok`; `detail` is, when not ok, why and what to do.
- `PrivacyStatus`: `log_ip` (`masked` / `full`), `log_query` (`strip` / `keep`), `retention_days`, `parts`, `notes`.
- `Failures`: why a part could not be applied, `None` for a part that went through: `nginx`, `journal`, `system_files` (one entry per failed target), `nginx_files`.

### `status`

`GET /privacy/status`: reads the settings and answers `read_status` with no failures.

### `apply`

`POST /privacy/apply`: brings the system to the stored settings under `APPLY_LOCK`, then answers what holds. A part that could not be applied comes back `ok: false` with the reason; only unreadable settings fail the call, and then nothing is touched (applying defaults instead would switch the protection off).

### `ensure_at_startup`

Spawned when the agent starts: a fresh install, an update and a restored `panel.db` all reach the stored settings without anyone pressing a button. It runs again once a day (`DAY`) after that, which also deletes rotated files that have passed the retention on a server too quiet for logrotate to turn them over, and puts the log format back after a package upgrade replaced `nginx.conf`. Each failure is logged as a warning ("privacy settings not fully applied") and the list goes to `crate::notify::privacy_applied`. Unreadable settings are logged and the logs are left as they are.

### `apply_settings`

Order: `nginx::apply_log_privacy(mask_ip, strip_query)`; when that returns `Ok(true)` (nginx was changed and reloaded), `wait_for_nginx_reload`; then `apply_journal`, `apply_rotate(&NGINX_FILES)`, and `apply_rotate` for each of `SYSTEM_FILES`.

### `read_status`

Reads nginx (`read_nginx`), journald's merged configuration (`systemd-analyze cat-config systemd/journald.conf` through `journald_conf`), and on a blocking thread the journal reading and the logrotate readings. If that thread panics the journal part becomes "Could not be read." with the error. The three parts are `nginx_logs`, `journal`, `nginx_log_files`; the apply failures are merged in: the journal part takes the journal failure and every system-file failure joined with spaces; a failure text is put before any existing `detail` and sets `ok: false`.

### `notes`

The fixed notes the status always carries:

- nginx's error log always holds full visitor addresses: nginx cannot change its format. It is rotated and deleted together with the access log.
- Masking and leaving out query strings apply to lines written from now on. Lines already in the logs stay as they are until the log retention deletes them.
- Mail and SSH log full addresses to the system journal (and to mail.log and auth.log where rsyslog is installed), fail2ban logs the addresses it bans. These are not masked; the log retention deletes them.
- The journal is deleted in whole files. When a limit is first set or lowered, a journal file that holds entries older than the limit goes with the newer entries in it, which on a quiet server can be most of the journal.
- Sites and apps behind nginx still receive the visitor's full address and may log it themselves.

### `why`, `age_secs`, `epoch_secs`, `mtime`

`why` turns an error into a sentence fragment for `detail` in the command's own words: a subprocess error is `<cmd>: <stderr>`, a missing executable is "command not found".

### Running processes: has a daemon started since its configuration changed?

- `parse_proc_stat`: `comm` and start time (clock ticks since boot) from `/proc/<pid>/stat`. The name sits in parentheses and may itself hold spaces or parentheses, so it is taken between the first `(` and the LAST `)`. After the name come state, ppid, ...; starttime is field 22 of the line (the 20th whitespace field after the name).
- `PROC_TICKS_PER_SEC = 100`: `/proc` counts a process's start in USER_HZ ticks, 100 a second on every architecture Ubuntu runs on.
- `newest_process_start(comm)`: when the newest process called `comm` started, in seconds since 1970 (`btime` from `/proc/stat` plus ticks / 100). nginx starts new workers on every reload, so for nginx this is the time of its last start or reload. In a container whose `/proc/stat` shows its own boot time the result lies in the future, and the checks built on it find nothing to complain about.
- `START_SLACK = 2` seconds: the start time is rounded down to the second twice over (boot time and ticks), so a daemon restarted right after a write can look a moment older than the file.

### nginx's access log

- `NginxReading`: `NotInstalled`; `Broken(String)` when nginx's configuration does not pass its own test; `State { state, running, reloaded, pending }` where `reloaded` means nginx has started or reloaded since its configuration changed, and `pending` means an apply would still change nginx's files.
- `nginx_processes`: returns (nginx is running, it has started or reloaded since its configuration last changed). "Changed" is the newest mtime of `nginx::NGINX_CONF` and `nginx::LOG_PRIVACY_CONF`; reloaded means newest start plus `START_SLACK` is at least that.
- `wait_for_nginx_reload`: a reload returns at once and nginx starts its new workers a moment later. Until then requests are logged the old way, and the status read right after an apply would say so. It polls `nginx_processes` up to 30 times, 100 ms apart (3 s), and stops once nginx is not running or has reloaded.
- `read_nginx`: `nginx::dump_config`; a missing executable is `NotInstalled`, any other error `Broken(why)`; otherwise `nginx::log_state`, the process check, and `nginx::log_privacy_pending`.
- `log_words(mask, strip)`: the four sentences used for `wanted` and `actual` ("Full visitor addresses and full URLs (nginx's standard format).", "Visitor addresses masked; URLs in full.", "Full visitor addresses; query strings left out of URLs and referrers.", "Visitor addresses masked; query strings left out of URLs and referrers.").
- `places`: lists at most 5 `file line N` places, then "N more".
- `nginx_part` (id `nginx_logs`, label "Web server access log"):
  - Not installed: ok only when nothing is wanted. Broken: not ok, "Fix the configuration, then apply again." plus the error.
  - `http_off`: nginx writes no access log; ok.
  - Only the panel's format in http (`http_ours > 0`, no full logs): `log_words` of what is in force; ok when it matches the settings.
  - Both the panel's and a full access_log: "Every request is logged twice, one of the two in full.", with the places to remove or change.
  - Neither: when something is wanted, nothing is pending and full logs exist, the detail says the access_log is written in a way the panel does not rewrite (its own format, or not on a line of its own) and asks for `access_log <path>;` or the format name `nginx::LOG_FORMAT_NAME`. In the operator's own format the panel cannot tell what is logged, so `actual` names the format ("<NGINX_CONF> writes the access log in a format of its own (`<name>`).") or falls back to the standard-format sentence; ok only when nothing is wanted.
  - Access logs set elsewhere (vhosts) are reported only while something is wanted: not ok, with places and the advice to add the format name or remove the line, then reload.
  - nginx not running: " nginx is not running." is appended (this is ok: nothing is logged the old way either). Running but not reloaded since the change while wanted and not pending: not ok, "Reload nginx.".
  - Whenever not ok and either pending or no other detail: "The settings are saved but not applied to nginx; apply them again." goes first.

### The systemd journal

- `JOURNAL_LABEL = "System logs (mail, SSH, services)"`, `JOURNALD_DROPIN_DIR = "/etc/systemd/journald.conf.d"`, `JOURNAL_DIR = "/var/log/journal"`.
- `JOURNALD_DROPIN = "/etc/systemd/journald.conf.d/90-vps-panel-retention.conf"`: sorted late, so it wins over the distribution's own drop-ins. The size limit the installer puts in `journald.conf` is another key and stays.
- `DEFAULT_FILE_SECS = 2_629_800`: journald's `MaxFileSec` when nothing sets it (one month).
- `journal_limits(days)` returns (`MaxRetentionSec`, `MaxFileSec`) in days for "keep N days". journald deletes by time only whole archived files, and goes by a file's FIRST entry (`journal-vacuum.c` compares the timestamp in the file's name). With a new file every S days and a limit of N-S days, the oldest entry left is never older than N days. S is `ceil(days / 30)`: one day up to 30 days, growing after that, so the number of files stays far below journald's limit of 100 (`SystemMaxFiles`), which would otherwise cut a long retention short. Examples: 7 -> (6, 1), 30 -> (29, 1), 365 -> (352, 13).
- `journald_dropin(days)`: the drop-in file. Its header says it is managed by vps-panel (Settings > Privacy), that journald deletes a journal file whole once its first entry is older than MaxRetentionSec and starts a new file every MaxFileSec so no entry is kept longer than N days, and that the size limit in journald.conf still applies; then `[Journal]`, `MaxRetentionSec=<r>day`, `MaxFileSec=<f>day`.
- `journald_has_read(dropin)`: whether journald (`systemd-journal` process) started after the drop-in was last written; `None` when either cannot be told (no such file, no journald).
- `apply_journal(days)`:
  - When the file differs from what is wanted it is written (directory ensured `0o755`, file `0o644`) or removed; on removal the directory goes too when it is left empty.
  - When nothing changes, a restart that failed last time is tried again (wanted, and journald has not read the file).
  - journald reads its configuration only when it starts, so `systemctl restart systemd-journald` follows. A failed restart says the limit is saved (or taken out) but journald could not be restarted, and that the change applies from journald's next start.
  - With a limit set, journald deletes by time only when it rotates a file, so `journalctl --rotate --vacuum-time=<MaxRetentionSec days>d` runs now so what is past the limit goes at once. A failure says older entries could not be deleted right away and journald deletes them at its next rotation.
- `parse_timespan`: a systemd time span (`"6day"`, `"1month"`, `"2h 30min"`, `"90"`) in seconds. A bare number is seconds; units: us/usec/μs/µs, ms/msec, s/sec/second(s), m/min/minute(s), h/hr/hour(s), d/day(s), w/week(s), M/month(s) = 2_629_800, y/year(s) = 31_557_600. Unknown units and empty input give `None`.
- `JournaldConf`: what journald's configuration says once the main file and every drop-in are merged (the output of `systemd-analyze cat-config`: the files in the order journald reads them, the last assignment of a key wins). `retention` is `MaxRetentionSec` in seconds, `None` when off (0 or empty). `file` is `MaxFileSec` in seconds, `None` when no file sets it, `Some(0)` when off. `max_use` is `SystemMaxUse`. Lines starting `#` or `;` are comments.
- `JournaldConf::longest_kept`: the age the oldest entry can reach: a file is deleted when its first entry passes the limit, and may by then hold a whole file span more, so retention plus file span (default `DEFAULT_FILE_SECS`). `None` when nothing limits it by time (no retention, or `MaxFileSec=0`: without time-based rotation a file never has to end).
- `journal_file_start(name)`: when an archived journal file begins. journald puts the time of the file's first entry at the end of its name, `system@<id>-<sequence>-<microseconds, hex>.journal`; the last two dash fields must be 16 hex digits each.
- `oldest_journal_file(dir)`: the start of the oldest archived journal file of this machine (every machine-id directory under `dir` is looked at). The files still written to (`system.journal`) are not counted; with one file per day they are young.
- `JournalReading`: `conf`, `read_by_journald`, `our_file`, `oldest_file_days`. `days_up` rounds seconds up to days.
- `journal_part(days, journal, files)` (id `journal`): `wanted` is "Deleted after N days." or "No time limit: kept as the system sets it.". Unreadable configuration is ok only when nothing is wanted and the drop-in is absent. No limit wanted but the drop-in still there: "<file> is still there; apply again.". Limit wanted: if `longest_kept` exceeds it, either another file sets MaxRetentionSec or MaxFileSec after the drop-in (see `systemd-analyze cat-config systemd/journald.conf`) or the limit is not set; if journald has not read the file, "journald has not been restarted since the limit was saved" (and `actual` says it still runs with its earlier settings); if the oldest archived file is older than the limit, the detail names `journalctl --rotate --vacuum-time=<n>d`. An operator's own stricter limit is fine. The rsyslog / ufw / fail2ban readings are appended as "Text logs in /var/log: ..." and their problems count against this part.

### Log files logrotate turns over

- `RotateTarget`: a package's logrotate file and the copy of it the panel puts in front. Two logrotate entries for one log are an error that stops the later one, and editing the package's file (a conffile) would make its next upgrade ask what to keep. So the package's file is never touched: `over` sorts before it in `/etc/logrotate.d` and says `ignoreduplicates`, which makes logrotate use the first entry for a log and pass over the later one. `what` is for the status line.
- `NGINX_FILES`: "nginx's access and error logs", `/etc/logrotate.d/nginx`, over `/etc/logrotate.d/0-vps-panel-nginx`.
- `SYSTEM_FILES`: text files that hold the same lines as the journal (rsyslog writes auth.log and mail.log from it) or addresses of their own. Ubuntu keeps four weeks of each, which a shorter limit on the journal alone would not touch. A file whose package is not installed is skipped. Entries: "syslog, auth.log and mail.log" (`/etc/logrotate.d/rsyslog` / `0-vps-panel-rsyslog`), "ufw.log" (`ufw` / `0-vps-panel-ufw`), "fail2ban.log" (`fail2ban` / `0-vps-panel-fail2ban`).
- `LOGROTATE_CONF = "/etc/logrotate.conf"`.
- `Stanza`: one `paths { ... }` block. `period` is the days between rotations when the block says; `rotate`; `blocker` is a directive that makes "N old files" mean something else than N periods, and such a block is left alone.
- `Line`: one entry per line of the text. `Keep` (copied as it is), `Open(n)` (the `{` line of stanza n), `Frequency(n)` (how often stanza n rotates), `Replaced` (`rotate`, `maxage`, `ignoreduplicates`: the panel's lines replace them).
- `Scan`: `stanzas`, `lines` (one per text line), and `period` / `rotate` found outside any block, for blocks that do not say.
- `period_days`: daily 1, weekly 7, monthly 31, yearly / annually 366.
- `scan_logrotate(text, global)`: logrotate's files are read a line at a time: the paths, `{`, one directive per line, `}`. A file laid out another way is refused rather than guessed at. `global` allows directives outside a block (`/etc/logrotate.conf`); in a package's file they would change the defaults of every file read after the panel's copy, so there they are refused. Script sections (`prerotate`, `postrotate`, `firstaction`, `lastaction`, `preremove` up to `endscript`) are skipped, so a word of a script is not a directive. Blockers: `hourly`, `size`, `minsize`, `maxsize`, `minage`, `dateext`, `dateyesterday`, `datehourago`, `dateformat`, `olddir`, `start`, `extension`, `addextension`, `compressext`. Errors: "a block without a log file", "`<line>` outside a log block", "`<line>` inside a log block" (braces inside a block), "a log block that does not end".
- `logrotate_defaults`: how often and how many old files for blocks that do not say: what `/etc/logrotate.conf` sets (Ubuntu: weekly, 4).
- `render_override(target, package_text, days, default_period)`: the copy of a package's logrotate file that keeps nothing older than `days`. Every block keeps its own rhythm and gets `rotate` set to the number of whole periods that fit, less the one still being written (nginx, daily, 7 days: the live file and 6 old ones), i.e. `days / period - 1`, plus `maxage <days>` and `ignoreduplicates` right after the `{` line. A block that rotates less often than every `days` days (or says nothing and has no default) is made `daily` and its own frequency line is dropped. Refused with a sentence naming the package file: an unparseable layout ("set its `rotate` by hand"), no log files ("names no log files"), a blocker word ("uses `<word>`, which the panel does not rewrite; set how long these logs are kept there by hand"). The header comment written into the copy says it is managed by vps-panel (Settings > Privacy), keeps logs N days, is a copy of the package file with "rotate" set so that no file holds lines older than that, that "ignoreduplicates" makes logrotate use this copy and pass over the same logs in the package file which stays as installed, and that clearing the setting removes the file.
- `kept_period`: the block's own period (or the default), when it fits into `days` at least once.
- `wildcard`: `*` and `?` as a shell matches them in a file name.
- `rotated_base`: the log a rotated file belongs to: `access.log.3.gz` and `access.log.1` give `access.log`. Compression suffixes stripped: `.gz`, `.bz2`, `.xz`, `.zst`, `.lz4`, `.Z`; the number must be 1 to 4 digits. `None` for a name logrotate's numbering does not make (dated names, `.old`, no number).
- `rotated_files(pattern)`: the rotated copies of the logs `pattern` names (a path, wildcards in its last part only; a directory with wildcards or a `[` class gives nothing), each with its mtime. A link or a directory with such a name is not a log file (checked with `symlink_metadata`).
- `rotated_limit(days, period)`: seconds after its last line at which a rotated file is past the limit: its first line is one period older than its last, so `(days - period) * DAY` (saturating).
- `sweep(scan, days, default_period)`: deletes the rotated files that hold lines older than `days`: the ones a lowered limit leaves behind (logrotate only ever removes the one file past its count), and the ones of a log too quiet to be rotated. Period falls back to the default, then 1. Returns the count.
- `logrotate_errors(stderr, target)`: the `error:` lines of a failed `logrotate -d` that are about the panel's file or the one it stands in front of (matched as ` <basename>:` or ` <basename>,`).
- `apply_rotate(target, days)`:
  - Desired content is `render_override` when a limit is set and the package file exists. When the package file cannot be rewritten, it is not the panel's to rewrite: a copy from an earlier layout is removed and the error returned. Setting off or package not installed means no copy.
  - Writes (`0o644`) or removes the copy only when it differs. After a write, `logrotate -d /etc/logrotate.conf` validates it: logrotate reads the whole directory in one run, and `-d` reads it the same way and changes nothing. Errors about our files (or logrotate not runnable) put the previous copy back (or remove the new one) and fail with "logrotate did not accept <file>, so it was put back: ...".
  - With a limit set, `sweep` runs on the copy and logs how many rotated copies past the retention were deleted.
- `RotateReading`: what logrotate does with a target's logs now. `target`, `kept` ("at most 7 days" and the like), `ok`, `problems`.
- `read_rotate(target, days)`: `None` when the package's file is not there (not installed). The copy stands in front of the package's file while it exists, so it governs the "kept" estimate (`period * (rotate + 1)`, maximum over blocks, falling back to the logrotate.conf defaults; "for a time the panel could not work out" otherwise). Problems: copy still there with no limit; render error; copy missing or out of date; rotated copies older than the limit still present, with a day of slack because the files turn over once a day.
- `nginx_files_part` (id `nginx_log_files`, label "Web server log files"): with no `/etc/nginx` it says nginx is not installed (ok). With nginx but no package logrotate file, nothing rotates nginx's log files; with a limit wanted that is not ok and the detail says to put nginx's logrotate file back (it comes with the nginx-common package) and apply again, and until then to delete old files in `/var/log/nginx` by hand. `wanted` is "Deleted after N days." or "No change: kept as nginx's package sets it.".

### Tests

- `settings_default_to_todays_behaviour`: defaults; full values; `full`/`keep`/empty are defaults. Undocumented values (`MASKED`, `yes`, `6`) give the default, not a guess. Retention rejects `3651`, `-7`, `7.5`, `seven`, `0`; accepts `" 7 "` and `3650`.
- `settings_are_read_from_the_panels_database`: before the panel made its tables, defaults; an empty table, defaults; unrelated keys (`privacy.server_geo`, `dns.ns_pair`) are ignored.
- `mask_ip_is_the_contracts_form`: the IPv4/IPv6 examples including uppercase, `::1` -> `::`, `::ffff:203.0.113.87` -> `::`, `fe80::1` -> `fe80::`; rejects empty, partial IPv4, hostnames, scoped IPv6 (`fe80::1%eth0`), CIDR, two addresses.
- `proc_stat_gives_the_name_and_the_start_time`: a real nginx line, a name with spaces and parentheses (`a b) c`), garbage.
- `a_running_process_has_a_start_time_in_the_past`: the test process's own start is within the last hour and not in the future; an unknown name gives `None`.
- `the_journald_file_for_seven_days`: exact drop-in text for 7 days (`MaxRetentionSec=6day`, `MaxFileSec=1day`). What it sets reads back as "nothing older than N days" for 7, 8, 29, 30, 31, 90, 365, 3650, and a long retention does not make more files than journald keeps (at most 30 files per retention). `journal_limits(30) == (29, 1)`, `(365) == (352, 13)`.
- `time_spans_as_systemd_writes_them`: the accepted and rejected spans listed under `parse_timespan`.
- `CAT_CONFIG`: `systemd-analyze cat-config systemd/journald.conf` on Ubuntu 24.04 after the installer set the size limit (`SystemMaxUse=1G`), shortened.
- `journalds_merged_configuration_is_read`: stock has no time limit; with the drop-in, 30 days; a later file wins and an empty value takes a setting back; a limit with the default month-long files keeps up to a month more; without time-based rotation (`MaxFileSec=0`) a file never has to end.
- `archived_journal_files_carry_the_time_of_their_first_entry`: system and user files parse; the file being written to, a damaged one (`.journal~`), short fields and other names do not; the oldest across a machine directory is found; a missing directory gives `None`.
- `the_journal_part_says_what_holds`: nothing wanted, nothing set; wanted and in force; saved but journald still runs with what it read at its start; old files that a vacuum should have taken (`--vacuum-time=6d`); wanted but not set; set then overridden by a later file ("Another file"); switched off with the file still there; an operator's own stricter limit is fine; the text files beside the journal count too.
- `the_nginx_part_says_what_holds`: stock with nothing wanted; both on; saved not applied yet (exact detail sentence); applied but nginx.conf's own access_log is one the panel leaves alone (names `line 41`); half of what is wanted; switched off but still on; a hand-written vhost with its own log is reported with what to do (mentions `vps_panel_privacy`), and does not matter while nothing is wanted; nginx.conf with a format of the operator's own is named and left alone; logged twice (a package upgrade put its nginx.conf back); written and tested but not reloaded ("Reload nginx"); stopped is ok since nothing is logged the old way either; not installed; broken.
- `NGINX_ROTATE`, `RSYSLOG_ROTATE`, `FAIL2BAN_ROTATE`, `LOGROTATE_GLOBAL`: the files Ubuntu 24.04's packages install, tabs and all.
- `logrotate_files_are_read_block_by_block`: line kinds for nginx; rsyslog's six paths, weekly 4; the global file gives weekly 4; a word of a script is not a directive; layouts refused rather than guessed at (directive before a block, one-line block, unterminated block, paths without a block, block without paths).
- `the_copy_of_nginxs_logrotate_file_for_seven_days`: exact output for 7 days; more than the package's two weeks (90 days, `rotate 89`) works the same way; the copy reads back as what it sets.
- `weekly_logs_keep_their_rhythm`: one week keeps only the file being written (`rotate 0`), which is at most a week old; 30 days fits four weeks (`rotate 3`); fail2ban's file with its blank lines, comments and four-space indent; a block that says nothing takes logrotate.conf's rhythm; monthly does not fit into 7 days, so daily and the old line goes; nothing says how often, daily as well.
- `a_logrotate_file_the_panel_cannot_reason_about_is_left_alone`: `size`, `dateext`, `hourly`, a directive outside a block, no log files; each error names the package file.
- `only_logrotates_numbered_files_count_as_rotated`: `rotated_base` and `wildcard` cases.
- `the_sweep_deletes_rotated_files_past_the_limit_and_nothing_else`: daily files as logrotate leaves them, 14 kept so far; a log nothing wrote to for a month and its old copy; files not logrotate's (a dated backup, `notes.txt.1`, a directory, a symlink) are never touched however old. At 7 days daily, a file last written more than 6 days ago began more than 7 days ago: `.1` to `.6` stay, `.7` to `.14` and `error.log.1` go (9 deleted); again, nothing left to do. Weekly files at 30 days: one last written more than 23 days ago holds lines older than 30.
- `only_logrotate_errors_about_our_files_count`: three of the sample error lines concern nginx / the copy; a mariadb error is ignored.
- `the_real_logrotate_takes_the_copy_and_the_package_file_stays` (ignored; run `cargo test -- --ignored the_real_logrotate` on a disposable machine with nginx's and logrotate's packages; root only, writes into `/etc/logrotate.d` and `/var/log/nginx` and takes everything out again): the package file stays byte-identical; logrotate reads the directory without an error and rotates the nginx logs by the copy; a longer limit (60 days) than the package's own; cleared, only the package's file is left unchanged and it keeps "at most 15 days".
- `the_endpoints_apply_and_report_on_a_real_machine` (ignored; `cargo test -- --ignored the_endpoints --nocapture`, by itself, on a disposable machine with nginx running from the stock nginx.conf and logrotate installed; root only): turns every setting on through the two routes, prints what they answer, and turns everything off again. Where journald cannot be restarted (a container) the journal part says so. Before anything is applied the settings are stored and the system still does what it did; the panel sends `{}` to apply, and no body at all is as good; everything off restores what the packages installed, to the byte, and removes `nginx::LOG_PRIVACY_CONF`, the nginx copy and `JOURNALD_DROPIN`.

## `agent/src/handlers/privacy_subject.rs`

Personal data requests (Settings > Privacy): what this server holds about one email address or one IP address outside `panel.db`, and erasing it from the sources where that can be done safely.

- Search is read-only. Every source has a time limit and a size limit, and one that cannot be read answers with a note instead of failing the call.
- Erase replaces the subject inside nginx's log lines and the logs of finished tasks (an IP by its masked form, an email by `[erased]`) and touches nothing else: the journal cannot be edited, a ban is the operator's decision, and mailboxes belong to the Mailboxes page.
- The value is never passed to a shell. It reaches a regular expression and journalctl's `--grep` only escaped, and it is never written to the agent's own log (which is the journal this tool searches).

### Limits and paths (constants)

- `MAX_SAMPLES = 20`: samples per source, newest first.
- `MAX_SAMPLE_CHARS = 500`: one sample is cut after this many characters.
- `SEARCH_SOURCE_LIMIT = 45 s`: a search stops reading one source after this long, and all of them after `SEARCH_TOTAL_LIMIT = 60 s` (they run side by side, so the two rarely differ). The panel waits 280 s for the answer.
- `SEARCH_MAX_BYTES = 4 GiB`: bytes of log text (after decompression) one file source reads at most.
- `MAX_LOG_FILES = 400`: log files one source looks at, newest first.
- `JOURNAL_MAX_LINES = 200_000`: matching journal lines read at most (`mail_log.rs` has the same limit).
- `JOURNAL_MAX_LINE_BYTES = 64 KiB`: one journal line is cut after this many bytes before it is looked at.
- `TASKS_MAX_BYTES = 512 MiB`: bytes of task logs read at most.
- `QUICK_LIMIT = 10 s`: for the quick sources (fail2ban, the mail queue, a maildir's size).
- `ERASE_SOFT_LIMIT = 120 s`: an erase starts no new log file after this long, and `ERASE_HARD_LIMIT = 240 s` gives up on the file it is rewriting after this long; that file is then left exactly as it was. (nginx in front of the panel waits 300 s.)
- `REOPEN_WAIT = 15 s`: how long nginx gets to reopen a log that was replaced under it.
- `FOLLOW_LIMIT = 30 min`: a process that still writes to the replaced file after `REOPEN_WAIT` is followed for this long; what it writes there is copied to the new file.
- `REWRITE_HEADROOM = 32 MiB`: free space a rewrite wants on top of the size of the file.
- `NGINX_LOG_DIR = "/var/log/nginx"`, `TRASH_DIR = "/var/lib/vps-panel/trash"`, `FAIL2BAN_DB = "/var/lib/fail2ban/fail2ban.sqlite3"`.
- `JOURNAL_KEPT`: the note "The system journal cannot be edited; these lines go when the log retention removes them."

### Request and response shapes (the privacy contract)

These types are the privacy contract with the panel.

- `SubjectReq`: `kind`, `value`. `EraseReq`: `kind`, `value`, `sources` (`#[serde(default)]`, empty when absent).
- `SubjectSource`: `id`, `label`; `count` is the matching records (lines, rows, messages); `samples` holds up to `MAX_SAMPLES` of them, newest first; `truncated` means more may exist than were counted (a limit was reached or a part of the source could not be read), and the note says which; `erasable` means `POST /privacy/subject/erase` acts on this source; `note`.
- `SubjectReport`: `kind`; `value` is the value as it was searched for (trimmed, lowercased, an address in its usual text form); `sources`.
- `EraseOutcome`: `id`, `ok`, `changed` (records really rewritten), `detail`. `SubjectEraseResult`: `results`.
- `source(id, label, erasable, note)` builds an empty `SubjectSource`.
- `SOURCES`: the source ids this agent knows, and whether erase acts on them: `nginx_access` (yes), `nginx_error` (yes), `journal_mail`, `journal_ssh`, `journal_other`, `system_logs`, `fail2ban`, `mailboxes`, `forwarders`, `maildir`, `mail_trash`, `mail_queue` (all no), `task_logs` (yes).

### The subject: validation, exact matching, the replacement text

- `Kind`: `Email`, `Ip`.
- `Finder::Literal { re, email }`: an escaped literal (or a few spellings of one), with the characters around a hit checked in code (`email_bounds` / `v4_bounds`). `Finder::V6(addr)`: IPv6 has many spellings of one address, so every address-shaped token is parsed and compared (`next_v6`).
- `Subject` (`pub(crate)`): `kind`; `value` normalised, what is searched for and echoed back; `ip`; `finder`; `replacement`, what erase puts in its place.
- `EMAIL_LOCAL_EXTRA = b"!#%&'*+/=?^_{}~-"`: characters accepted in the local part besides letters, digits and the dot: what RFC 5321 allows without quoting, less `$`, the backtick and `|`, which no real address has.
- `parse_email`: one email address, lowercased. Quoted local parts, display names, address lists and non-ASCII domains (give those in their `xn--` form) are refused. Limits: whole address at most 254 bytes, ASCII only; local part 1 to 64 bytes, no leading or trailing dot, no `..`; domain at most 253 and must pass `crate::validate::is_safe_subdomain`. Error text: "enter one email address, like name@example.com".
- `parse_ip`: one IPv4 or IPv6 address. No range, no port, no brackets, no zone; at most 45 characters; the unspecified address is refused. An IPv4 address written as IPv6 (`::ffff:203.0.113.5`) is that IPv4 address (`to_canonical`). Error text: "enter one IPv4 or IPv6 address, like 203.0.113.5 or 2001:db8::1".
- `masked`: the masked form of the privacy contract: IPv4 with the last octet zeroed, IPv6 cut to its first three groups (same rule as `privacy::mask_ip`).
- `percent_encoded`: `encodeURIComponent`, how the address looks inside a query string (unreserved: alphanumerics and `-_.!~*'()`, everything else `%XX` uppercase).
- `email_spellings`: the spellings of an email address a log line can have: as it is, with only the `@` percent-encoded (`%40`), and fully percent-encoded (duplicates dropped).
- `v6_expanded`: all eight groups with their leading zeros, as the kernel logs an IPv6 address (UFW's `SRC=`).
- `pcre_escape`: a backslash before everything that is not a letter or a digit: in PCRE2 (journalctl `--grep`) that always means the character itself.
- `Subject::parse(kind, value)` (`pub(crate)`): `email` builds a case-insensitive, non-Unicode bytes regex of the escaped spellings joined with `|`, replacement `[erased]`. `ip` builds a literal regex for IPv4 or `Finder::V6` for IPv6; the value is the canonical text form, the replacement is `masked(ip)`. Any other kind: "kind must be \"email\" or \"ip\"".
- `Subject::is_its_own_replacement`: erasing would put the same text back (an address that is already in its masked form).
- `Subject::next_match(hay, from)`: the next exact occurrence in `hay` at or after `from`, as a byte range; `hay` starts at the start of a line. A literal hit that fails its bounds check is skipped by one byte and searched again.
- `Subject::matching_lines(part, on_line)`: calls `on_line` with every line of `part` that holds the subject (each line once).
- `Subject::rewrite(part, out)`: `part` with every occurrence replaced, appended to `out`; returns the number of lines that changed (not the number of occurrences).
- `Subject::journal_pattern`: the pattern for `journalctl --grep`: only a first filter (it knows nothing of what stands around a hit), every spelling escaped with `pcre_escape`, as `(?:a|b|...)`. Email: the three spellings; IPv6: every way to write the address (`v6_pattern`: groups with or without leading zeros, `::` at any run of zeros, `%3A` for a colon, the last two groups as IPv4); IPv4: the value.
- `v4_bounds`: `1.2.3.4` is not found inside `1.2.3.45`, `11.2.3.4`, `1.2.3.4.5` or a version number like `v1.2.3.4`. `::ffff:1.2.3.4` and `1.2.3.4:443` are that address. A dot after the hit is accepted unless a digit follows it: the end of a sentence, or a host name like `1.2.3.4.example.net`.
- `email_bounds`: `jane@example.com` is not found inside `maryjane@example.com`, `mary.jane@example.com`, `jane@example.com.au` or `jane@example.community`. A character next to a hit that is written as `%XX` (query strings) or `\xXX` (nginx's own escape) counts as the character it stands for (`unit_at`, `unit_before`), here and in `v4_bounds` and `next_v6`. Before: no alphanumeric, `.`, `_`, `+`, `-`, and an apostrophe only when nothing alphanumeric stands before it (`o'brien@...` is another address than `brien@...`). After: no alphanumeric or `-`, and a dot only when no alphanumeric follows it.
- `next_v6(hay, from, want)`: the next token in `hay` that is an IPv6 address equal to `want`, in any spelling. A token is a whole run of hex digits, colons and dots (at least two colons), less a colon or dot of the sentence around it; so `2001:db8::1` is not found inside `2001:db8::12` or `1:2001:db8::1`, which are other addresses. Trailing and leading `.` and single `:` are trimmed ("from 2001:db8::1." and "2001:db8::1: refused"), but not the `::` an address can end or start with. Tokens shorter than 2 or longer than 45 bytes are skipped.
- `clean_sample`: a matching record as it is shown to an admin: one line, no control or direction-changing characters (U+200E, U+200F, U+2028 to U+202E, U+2066 to U+2069 removed; tab becomes a space), at most `MAX_SAMPLE_CHARS` characters, ending in `…` when cut. A line can be megabytes; only its beginning (`MAX_SAMPLE_CHARS * 4 + 64` bytes) is ever decoded and shown.

### Log files: which ones, and reading them within limits

- `Packed`: `Plain`, `Gzip`, `Other` (compressed with something else, logrotate's `compresscmd`: not read), `Linked` (a link to a file in another place: not read or changed, and reported).
- `LogFile`: `path`, `name`, `packed`, `mtime`.
- `rotation(rest)`: what logrotate leaves after a log's own name: nothing, `.1`, `-20261124`, and a compression suffix after either (`.gz` is `Gzip`; `.zst`, `.xz`, `.bz2`, `.lz4`, `.Z` are `Other`).
- `Names`: which files of a directory are logs. `AnyLog`: every `<anything>.log` and its rotations. `Bases(list)`: these base names and their rotations.
- `log_name(name, names)`: the log's own name and how the file is packed; `None` for a file that is not one of the logs (and for dot files).
- `list_logs(dir, names, want)`: the regular files of `dir` that are logs and whose own name `want` accepts, newest first (then by name). Links are not followed (`symlink_metadata`); one to a file that is not in this list anyway is listed as `Linked` (`links_elsewhere`), so the report says that it was not looked into.
- `is_error_log`: the base name contains `error`. `nginx_logs(dir, errors)`: nginx's access logs in `dir` (every log there that is not an error log) or its error logs.
- `SYSTEM_LOGS`: text logs outside nginx's directory that name addresses: rsyslog's copies of the journal, the firewall's and fail2ban's own logs, Rspamd, MariaDB and PostgreSQL. `/var/log` with bases `syslog`, `auth.log`, `mail.log`, `mail.err`, `mail.warn`, `mail.info`, `kern.log`, `ufw.log`, `fail2ban.log`, `daemon.log`, `user.log`, `messages`, `debug`; and `AnyLog` in `/var/log/rspamd`, `/var/log/mysql`, `/var/log/postgresql`. `system_logs()` lists them all, newest first.
- `tool(cmd)`: a command the agent runs itself, without its secrets (every name in `exec::AGENT_SECRET_ENV` removed from the environment); `exec.rs` does the same for the commands that go through it.
- `Kid`: a child that is killed and reaped when it goes out of scope (`Drop`).
- `open_log(path)`: opens a log for reading without following a link (`O_NOFOLLOW`), with `O_NONBLOCK` so a FIFO put in its place cannot hang the open; refuses anything that is not a regular file.
- `End`: how reading a file ended: `Eof`, `Stopped` (the caller had seen enough), `Time`, `Bytes`.
- `READ_CHUNK = 1 MiB`; `MAX_LINE = 4 MiB`: a "line" longer than this is handed on in pieces.
- `read_parts(r, deadline, bytes_left, f)`: hands `r` to `f` in pieces that end at a line end, until it ends, `f` returns false, `deadline` passes or `bytes_left` is used up. `EINTR` is retried.
- `read_log(file, ...)`: reads one log file, through `gzip -dc` when it is compressed; the file is gzip's standard input, its name never an argument. `read_opened` does the work: an `Eof` from gzip that did not exit successfully is "is not a complete gzip file"; `Other` is "is compressed in a format that is not read here".
- `FileHits`: `count`, `samples`, `truncated`, `problems` (what could not be read, and why a search stopped early).
- `search_files(files, subj, deadline, max_bytes)`: counts the lines of `files` (newest first) that hold the subject.
  - More than `MAX_LOG_FILES` files: truncated, "only the newest 400 of N files were read".
  - Per file, the last matching lines of the file are its newest, so a ring of the remaining sample room keeps the last ones and they are added newest first.
  - A file that stops on time or bytes ends the whole search: "the search stopped at its time limit with N older files not read to the end" or "the search stopped after reading 4 GB, with N older files not read to the end". A file that cannot be read adds "<name> <why>" and the search goes on.

### Erasing inside log files

- `ErasedFiles`: what happened to the log files of one source. `changed` (lines rewritten), `files` (files that had such lines), `problems` (files that were left as they are, and why), `notes` (things to know about files that were rewritten).
- `EraseLimits`: `soft` (no new file is started after this), `hard` (the file in work is given up after this), `reopen_wait`. `starting_now` uses `ERASE_SOFT_LIMIT`, `ERASE_HARD_LIMIT`, `REOPEN_WAIT`.
- `erase_in_files(dir, files, subj, limits)`: files are created and renamed in `dir`, so this works only in a real directory that is root's own (or the agent's, where it does not run as root) and not group- or world-writable (`mode & 0o022 == 0`). In a directory another user can write to, a name could be swapped under the rename. Otherwise every file is reported as left alone ("<dir> is not a directory only root can write to, so nothing in it was rewritten"). It first calls `inplace::remove_stale_copies`, then rewrites file by file; after the soft limit it stops with "stopped at the time limit with N files not looked at; run the erase again to go on". The rotated files that were checked are remembered with their size and time (`Checked`, in memory, for the last 8 subjects), so the next run goes on with the others.

### `inplace` (non-Linux)

A stub: `remove_stale_copies` does nothing and `rewrite` fails with "<name>: log files can only be rewritten on Linux".

### `inplace` (Linux): rewriting a log file that a server may be writing to

nginx holds its logs open and appends to them. Writing a corrected copy and renaming it over the log would lose every line nginx writes to the old file afterwards, and truncating the log in place loses the lines written between the copy and the truncation. So this does what logrotate's `create` mode does, without losing the tail:

1. Write the corrected copy next to the log, with the log's owner, mode and times.
2. Swap the two names in one step (`RENAME_EXCHANGE`): the log's name is the copy now, and the old file, which nginx still writes to, has the temporary name.
3. Tell nginx to reopen its logs (USR1, as logrotate's postrotate does) and wait until no process has the old file open for writing.
4. Append what was written to the old file in the meantime to the new one, and delete the old file.

A rotated file nobody writes to takes the same path; steps 3 and 4 then find nothing to do. A `.gz` is unpacked, corrected and packed again.

- `Rewritten`: `changed`, `note`.
- `COPY_MARK = ".vps-panel-erase."`: part of the temporary name of a copy (and, after the swap, of the old file). The copy's name is `.<log name>.vps-panel-erase.<12 hex of a v4 UUID>`.
- `followed()`: the old files a thread of this process is still following (see `follow`).
- `remove_stale_copies(dir)`: removes copies an agent that was stopped mid-erase left behind. One erase runs at a time, so anything with the mark (a dot file containing `COPY_MARK`) that is not being followed is such a leftover; it holds log lines and must not stay.
- `FileId`: device and inode, read the same way for our own files and for the ones other processes hold (through `/proc/<pid>/fd/<fd>`), so the two always compare. `id_of_fd`, `id_of` (through `/proc/self/fd`; "/proc is not readable" otherwise), `id_of_path` (opens with `O_PATH | O_NOFOLLOW`).
- `Writer`: `pid`, `comm`. `comm_of` reads `/proc/<pid>/comm`.
- `writers_of(id)`: the processes (other than the agent) that have the file open for writing. `/proc/<pid>/fdinfo/<fd>` has `flags:\t0102001`: octal open flags; the last digit is the access mode (1 write only, 2 read and write), so `flags & 3 != 0` is a writer. Unreadable flags: assume it writes rather than lose its lines.
- `can_reopen(w)`: the only writer this knows how to ask to reopen its logs is `nginx` (by `comm`).
- `ask_to_reopen(writers)`: USR1 to the nginx master of every writer: it reopens its logs and tells its workers to (what `nginx -s reopen` and logrotate do). The master is the writer's parent when that parent is above pid 1 and is itself `nginx`, else the writer. The parent is read from `/proc/<pid>/stat` ("<pid> (<comm>) <state> <ppid> ...": the fields follow the last `)`).
- `exchange(a, b)`: swaps two names in one step (`renameat2` with `RENAME_EXCHANGE`). Neither name is ever missing, so a server reopening its log at that moment finds one of the two files.
- `Copy`: the corrected copy while it is written; after the swap, the name of the old file. Removed when it goes out of scope (`Drop`), unless `keep`. `Copy::create` makes it with `create_new`, mode `0o600`, `O_NOFOLLOW`, then `fchown` to the log's uid and gid. `Copy::finish(like)` gives the copy the mode (`& 0o7777`) and the access / modification times of the file it replaces and makes sure it is on disk (`sync_data`).
- `room_for(file, size)`: needs free space of at least the file size plus `REWRITE_HEADROOM`, else "<name>: not enough free disk space to rewrite it (N MB free, M MB needed)". The `statvfs` values are cast to `u64` because they are not `u64` on every Linux (hence `#[allow(clippy::unnecessary_cast)]`). When `statvfs` fails, not knowing is no reason to refuse; a full disk fails the copy.
- `rotated(name)`: "<name> was rotated while it was being rewritten and was left as it is; run the erase again". `timed_out(name)`: "<name> could not be rewritten within the time limit and was left as it is".
- `rewrite(file, subj, limits)`: `Other` compression is refused ("compressed in a format that cannot be rewritten here"). A file rotated away or deleted since the directory was listed (`NotFound` on open) counts as nothing changed. Most files hold nothing about the subject and are only read: a first pass reads (with the hard deadline, no byte limit) until the first match; a time-out there is "could not be read within the time limit and was left as it is"; no match means nothing to do. Then `room_for`, then `rewrite_plain` or `rewrite_gz`.
- `rewrite_plain`:
  - Refuses a file open for writing by any process that is not nginx: "<name> is open for writing by <comm or a process> (pid N), which cannot be told to reopen it, so it was left as it is".
  - Copies with the subject replaced up to the size seen at the start, syncs, then copies what arrived during the copy and the sync (up to the new size), so the swap leaves little behind; the rest follows after the swap. Then `finish` with the current metadata.
  - Checks that the log's name still points at the same file (else `rotated`), then `exchange`. From here on `copy.path` is the name of the old file.
  - If what now has the temporary name is not the file that was read, the log was rotated in the instant before the swap: what has the temporary name now was never read. It is put back (exchanged again), and anything a server appended to the copy in between follows it there (`retire` from the copy's length). If putting it back fails, `keep_as_log` renames the copy to `<log>.kept-<id>`, a name `remove_stale_copies` never touches, and the error names where the content is ("... could not be put back (<e>); its content is in <path>").
  - Otherwise `retire`. `Ok(None)`: done. `Ok(Some(writer))`: the note "<comm> (pid N) had not reopened <name> after 15 s; what it still writes to the old file is copied to the new one for the next 30 minutes", the old file is kept and handed to `follow`. An error: the old file goes with `copy`, what was copied is in place, and the error says the lines written during the rewrite could not all be carried over.
- `copy_from(src, offset, upto, out, subj, changed, last, deadline)`: copies `src` from `*offset` up to `upto` to `out` with the subject replaced: whole lines only, and the unfinished last one too when `last`. `*offset` moves past what was copied. `upto` is the size the file had when the caller looked: a server can append faster than this copies, and a copy that chased the end would never finish. A zero read means `upto` was reached or the file is shorter than it was. Each piece is written with one `write_all`: appended to a log that a server appends to as well, the lines of the two never mix. Pieces end at a newline, or at `MAX_LINE` without one. `Ok(false)`: the deadline passed.
- `carry_over(old, offset, live, subj, changed, last)`: appends what `old` has from `*offset` on to the log at `live`. Nothing new: the log is not even opened, and keeps its times. `live` missing and not `last`: logrotate is between its rename and its create, so it waits for the next round. Missing and `last`: the log is created with the old file's mode, owner and group. Uses a one-hour deadline.
- `retire(old, id, offset, live, subj, changed, wait)`: the old file after the swap: asks its writers to reopen (again every 2 s while they remain), carries over what they still write to it, until nobody has it open for writing. Nobody must be seen twice in a row: a process forked while `/proc` was being read is in the second reading. The final carry-over (with `last`) happens on that second quiet reading. `Ok(None)` when that is so; `Ok(Some(writer))` when `wait` passed first. Polls every 10 ms while quiet, 50 ms while writers remain, 1 s after 20 s.
- `follow(old, id, offset, old_path, live, subj)`: a writer that did not reopen in time: keeps carrying its lines over on a thread of its own (`log-follow`), up to `FOLLOW_LIMIT`, then a final carry-over, then deletes the old file and removes it from `followed`. What was already copied is freed right away (`fallocate` with `PUNCH_HOLE | KEEP_SIZE` over `0..offset`), so the erased lines are gone from the disk even while the old file still has a name. When no thread can be started the old file goes now, with what is still written to it (a warning is logged).
- `rewrite_gz`: unpacks with `gzip -dc` (the file as stdin) and packs into the copy with `gzip -nc`, both through `tool` and `Kid`, rewriting every piece; the hard deadline applies. Errors: not to the end in time (`timed_out`), "is not a complete gzip file and was left as it is", "could not be compressed again and was left as it is". No change: nothing done (the copy is dropped). Otherwise `finish`, same-file check, `exchange`, and if it was rotated in the instant before the swap the other file is put back (or kept, with its path named). No retire: nobody writes to a compressed rotation.

### `ERASE_RUNNING`, `erased_files_outcome`, `sentence`

- `ERASE_RUNNING`: one erase at a time. A `std::sync::Mutex` held on the blocking thread that does the work, so a caller that gives up waiting does not let a second one start under it.
- `erased_files_outcome(id, subj, done)`: "No line holds it." or "Replaced with <replacement> in N line(s) of M file(s).", followed by every note and problem as a sentence; `ok` when there were no problems.
- `sentence(text)`: `text` as a sentence: a capital first, a full stop last (unless it ends in `.`, `!` or `?`). A text whose first word contains a dot starts with a file name, and a file name keeps its case.

### `leftover_copies_loop`

At agent start and once a day: removes hidden copies an erase that was cut off left beside nginx's logs (`inplace::remove_stale_copies`), unless an erase is running.

### The system journal

- `JournalClass`: `Mail`, `Ssh`, `Other`.
- `journal_class(line)`: which service wrote a `journalctl -o short-iso` line (`<time> <host> <ident>[<pid>]: <text>`): ident starting `postfix` or `dovecot` is mail, `sshd` is SSH, anything else other. `None` (the line does not start with a digit) for the continuation of a message of several lines, which then takes the class of the line before.
- `Bucket`: `count`, `samples`. `JournalHits`: `mail`, `ssh`, `other`, `truncated`, `problem` (why the journal could not be read, or not to the end).
- `JournalHits::take(line, subj, last_class)`: takes one line of journalctl's output, newest first; counts it in its class's bucket when it really holds the subject (journalctl's grep is only a first filter) and keeps up to `MAX_SAMPLES` samples.
- `Streamed`: how a streamed command ended. `exit` is `None` when it was stopped (the deadline, or the caller had enough); `timed_out`; `stderr`.
- `stream_lines(cmd, args, deadline, on_line)`: runs `cmd` (without the agent's secret environment variables, stdin null, killed on drop) and hands its output to `on_line` a line at a time, each cut at `JOURNAL_MAX_LINE_BYTES`, until it ends, `on_line` returns false or `deadline` passes. Stderr is collected up to 4096 bytes. `Err`: it could not be started.
- `search_journal(subj, deadline, extra)`: every journal line that holds the subject, newest first (`journalctl -q --no-pager -o short-iso -r`), sorted by the service that wrote it. `extra` selects another journal (tests pass `-D <dir>`).
  - With `--grep` (plus `--case-sensitive=false` and `journal_pattern`) journalctl itself leaves out every entry that cannot match; the lines it prints are still checked here. A journalctl built without pattern matching (non-zero exit with "pattern matching" in stderr) is run again without `--grep`, with `--lines=200000`, and prints its newest lines instead.
  - At most `JOURNAL_MAX_LINES` lines are taken.
  - Exit 0 is fine; with `--grep`, exit 1 and no message is "no entry matched". Any other exit: truncated, "the journal could not be read: <first stderr line>" with the searched value replaced by "the value" (so the value never reaches a note) and cleaned. Stopped by the deadline: "the search stopped at its time limit before it reached the oldest entries". Stopped by the line count: "only the newest 200000 lines were looked at". Without grep, reaching the line count also marks it truncated. Not startable: "journalctl could not be started (<e>)".
- `journal_sources(subj, hits)`: the journal sources, none erasable, each note ending with `JOURNAL_KEPT` plus the problem as a sentence; `truncated` from the hits. `journal_mail` ("Mail server log (journal)", Postfix and Dovecot lines). For an IP, `journal_ssh` ("SSH log (journal)"). For an email there is no SSH source: an SSH line can only hold an email address by accident (a login name), so it is listed with the rest (counts added, samples appended and cut to `MAX_SAMPLES`). `journal_other` ("Other services (journal)": the firewall, apps, the panel itself).

### fail2ban

- `fail2ban_jails(status)`: the jails of `fail2ban-client status`, from the "Jail list:" line (`firewall.rs` reads the same line). Each name must be 1 to 64 characters of ASCII alphanumerics, `-` or `_`.
- `fail2ban_bans(status, ip)`: whether `fail2ban-client status <jail>` lists the address as banned ("Banned IP list:"; each entry parsed and canonicalised, so `::ffff:` forms match).
- `fail2ban_records(db, ip)`: one line per jail that holds the address in fail2ban's database, opened read-only with a 2 s busy timeout. Tables `bips` then `bans` (a jail found in `bips` is not repeated from `bans`), the address bound as a parameter. Each line: "N ban(s) on record, the last one on YYYY-MM-DD HH:MM UTC" (from `MAX(bancount)` and `MAX(timeofban)`).
- `search_fail2ban(subj)` (id `fail2ban`, "fail2ban bans", not erasable): the note says these are bans fail2ban holds for this address; a ban is a security measure and is not lifted by an erase (unban the address on the Firewall page if it should go); fail2ban drops a ban from its database by itself, one day after it was set unless `dbpurgeage` says otherwise. Only for an IP. Live bans: within `QUICK_LIMIT`, `fail2ban-client status`, then `status <jail>` for at most 64 jails; each banned jail gets "banned now". Problems (truncated): "fail2ban is not running, so its current bans could not be read", or "fail2ban did not answer in time, ...". Records from `FAIL2BAN_DB` (none when the file is missing) are merged per jail; failure: "fail2ban's database could not be read". `count` is the number of jails; samples "<jail>: <parts joined by "; ">".

### Mail: mailbox, forwarders, stored mail, the trash, the queue

- `maildir_of(email)`: the maildir of an address (Dovecot's `%d/%n` under `/var/vmail`, i.e. `/var/vmail/<domain>/<local>`), when the address is one a mailbox here can have (`crate::handlers::mail::mailbox_parts` accepts it).
- `folder_usage(dir, deadline, max_entries)`: files and bytes under `dir`, without following links. The bool is false when the walk stopped at `deadline` (checked every 256 entries) or after `max_entries`.
- `human_size`: kB (rounded up), MB or GB with one decimal.
- `search_mail_rows(state, subj)`: two sources from the mail database (`mail_conn`), within `QUICK_LIMIT`. `mailboxes` ("Mailbox"): a mailbox with this address on this server; it is not deleted here, delete it on the Mailboxes page. `SELECT email, quota_mb FROM virtual_users WHERE email = ? LIMIT 5`, samples "<email> (quota N MB)". `forwarders` ("Forwarders"): forwarders that have this address as their source or as a destination; not removed here, remove them on the Mailboxes page. Count from `COUNT(*)`, samples from the newest 20 (`ORDER BY id DESC`), "<source> -> <destination>". Values are bound parameters, so SQL wildcards and quotes in an address are only characters. When the database cannot be read both are truncated with " The mail database could not be read (is MariaDB running?), so this was not checked."
- `search_maildir(subj, deadline)` (id `maildir`, "Stored mail"): the mail stored for a mailbox with this address. It is not deleted here: deleting the mailbox on the Mailboxes page moves it to Files > Trash, where it is deleted for good after 30 days or when the trash is emptied. Mail in other mailboxes that was sent by or to this address is not searched. When the maildir is a real directory, count 1 and one sample "<dir>: [more than ]N files, <size>"; the walk is capped at 2,000,000 entries and `QUICK_LIMIT`.
- `search_trash(trash, subj)` (id `mail_trash`, "Mail of a deleted mailbox (Files > Trash)"): trash entries that are the maildir of this address (a deleted mailbox's mail is kept there, see `mail.rs::delete_mailbox`). The note says it is deleted for good `crate::handlers::files::TRASH_RETENTION_DAYS` days after the mailbox was, and to delete the entry there (or empty the trash) to do it now. Reads `meta.json` of at most 100,000 entries (`TrashMeta`), matching `original_path` exactly to the maildir; unreadable entries are skipped. Newest (`trashed_at`) first; sample "<original_path> (deleted <trashed_at>, trash entry <id>)".
- `queue_line(line, email)`: one line of `postqueue -j`: a description of the message ("<queue_name> <queue_id>: from <sender> to <up to 5 recipients>, arrived YYYY-MM-DD HH:MM UTC") when the address is its sender or one of its recipients (`address` or `orig_address`), compared case-insensitively. Anything that is not JSON is ignored.
- `search_mail_queue(subj)` (id `mail_queue`, "Mail queue"): messages from or to this address that Postfix has not delivered yet. They leave the queue when they are delivered or returned, after five days at the latest; nothing is removed from it here. Streams `postqueue -j` within `QUICK_LIMIT`, at most `JOURNAL_MAX_LINES` lines. Stopped early: truncated, "The queue is too long to read in one go, so there may be more." Failed: "The queue could not be read (is Postfix installed?)."

### Task logs (the `tasks` table of `panel.db`, which the agent writes)

- `task_logs_source(subj)` (id `task_logs`, "Task logs", erasable): lines in the logs of the panel's tasks (deploys, installs, certificates). Erase replaces the address (or IP address) with the replacement in the logs of finished tasks. A task and its log are deleted after `crate::ipc::tasks::TASK_RETENTION_DAYS` days.
- `open_panel_db(path)`: a connection of its own (read-write, no mutex, 5 s busy timeout), so a long read does not hold the one the task tracker writes through.
- `search_tasks(db, subj, deadline)`: `SELECT kind, started_at, log_blob FROM tasks ORDER BY started_at DESC`; every matching line counts; samples "<kind> (<started_at>): <line>", newest task first and within a task its last line first. Stops after `TASKS_MAX_BYTES` or the deadline ("The search stopped at its limit before it reached the oldest tasks."); unreadable: "The task logs could not be read." (both truncated).
- `erase_tasks(db, subj, deadline)`: task by task, newest first, re-reading each row by id.
  - A pending or running task is left alone and counted: a running task writes its whole log again every two seconds.
  - The replacement is ASCII put where ASCII was, so the rewritten log is valid UTF-8 (a log that is not is skipped).
  - `UPDATE tasks SET log_blob = ?1 WHERE id = ?2 AND log_blob = ?3`: only if the log is still what was read (a self-update's row gets a last line appended after it has ended).
  - Detail: "No finished task's log holds it." or "Replaced with <r> in N line(s) of finished tasks."; then " N running task(s) hold(s) it and was/were left alone; run the erase again when it has/they have finished."; " Stopped at the time limit; run the erase again to go on."; " The task logs could not be read or written to the end." `ok` only with no error, complete, and no running task.

### Putting a report together

- `masking_is_on(state)`: whether the panel is set to mask addresses in new log lines (`privacy.log_ip` is `masked`, which the privacy module applies to nginx).
- `replaces(subj)`: the sentence about what erase puts in place ("Erase replaces the address with [erased] and keeps the rest of each line." / "... with its masked form, <m>, and keeps the rest of each line.").
- `file_source(s, dir, listed, hits)`: fills a source from `FileHits`. A missing directory adds " There is no <dir> on this server." (not truncated); another listing error adds " <dir> could not be read: <e>." (truncated). Problems are listed after " Not everything was read:", at most 8, each as a sentence.
- `search_nginx(dir, subj, masking, deadline)`: the two nginx sources for the logs in `dir`. `nginx_access` ("Web server access log"): lines in nginx's access logs (the current ones and the rotated ones): for an IP, requests from this address and lines that hold it anywhere else; for an email, lines whose address, referrer or any other field holds it. `nginx_error` ("Web server error log"): lines in nginx's error logs (the current one and the rotated ones) that hold it. Both erasable, each with `replaces`. When masking is on, the subject is an IP and not already masked, the note adds that new log lines show the masked address for this visitor and only lines written before that can be found under the full address.
- `search_system_logs(subj, deadline)` (id `system_logs`, "Other log files in /var/log", not erasable): lines in the text logs next to the journal: syslog, auth.log, mail.log, kern.log and ufw.log (copies rsyslog keeps of journal lines), fail2ban.log, and the logs of Rspamd, MariaDB and PostgreSQL. They are not rewritten here: logrotate deletes them on its schedule, after four weeks unless that was changed.
- `unread(id, label, erasable)`: the source used when a search task panicked: truncated, "This could not be searched: the agent failed while reading it."

### `search`

`POST /privacy/subject/search`. Parses the subject (an invalid value is a 400 before anything is read). Each source stops `SEARCH_SOURCE_LIMIT` after it started, and all of them at `overall` = start plus `SEARCH_TOTAL_LIMIT` (a source can wait for a free thread first, so the per-source limit is `min(overall, now + limit)`). nginx, system logs, task logs and (for an email) maildir plus trash run on blocking threads; the journal, and fail2ban (IP) or mailbox/forwarder rows plus the queue (email) run as async tasks; all side by side.

Source order in the report: `nginx_access`, `nginx_error`, the journal sources, `system_logs`; then for an IP `fail2ban`; for an email `mailboxes`, `forwarders`, then what is on disk (`maildir`, `mail_trash`), then `mail_queue`; finally `task_logs`. A search part that failed outright is replaced by `unread` sources.

### `erase`

`POST /privacy/subject/erase`. Parses the subject; more than 64 source ids is "too many sources"; duplicate ids are dropped, order kept. The work runs on a blocking thread that takes `ERASE_RUNNING` with `try_lock` (a poisoned lock is taken over); when another erase holds it the answer is a conflict: "Another erase is still running. Try again when it has finished." The log line it writes has the kind, the number of sources and the lines changed, without the value: this line goes to the journal.

### `erase_source(id, subj, nginx_dir, panel_db)`

- An unknown id: "This agent has no source with that name." (the id is echoed through `clean_sample`, so control sequences are stripped). A known but not erasable source: "Nothing is erased from this source here; its note in the search result says what happens to it."
- A subject that is its own replacement: ok, nothing changed, "<value> is already a masked address; there is nothing to replace it with."
- `nginx_access` / `nginx_error`: `erase_in_files` over `nginx_logs` with fresh `EraseLimits`; a missing directory is ok ("There is no <dir> on this server."); another listing error is refused.
- `task_logs`: `erase_tasks` with a deadline of `ERASE_SOFT_LIMIT`.

### Tests

Helpers: `email`, `ip` (parse), `found`, `erased` (rewrite and line count), `scratch` (a fresh `0o755` temp directory), `gzip`, `gunzip`, `set_mtime`, `far` (120 s ahead), `NO_DB`.

Validation:

- `one_email_address_is_accepted_and_lowercased`: trimming, lowercasing, `o'brien@`, `_` and `-` in the local part, an `xn--` domain, a 64-character local part.
- `anything_that_is_not_one_plain_email_address_is_refused`: the full list of refused inputs, among them address lists, display names, quoted local parts, header injection (`\nbcc:`), literal IP domains, non-ASCII, dot rules, shell metacharacters (`$(id)`, backtick, `|`, `;`), path tricks, NUL, regex-looking input (`.*@.*`), a 65-character local part and an overlong domain. Each must be `AgentError::Invalid`.
- `one_ip_address_is_accepted_and_normalised`: case and zero compression of IPv6; an IPv4 address in IPv6 clothes (`::ffff:203.0.113.5`, `::FFFF:CB00:7105`) is searched as the IPv4 address; `127.0.0.1` is accepted.
- `anything_that_is_not_one_ip_address_is_refused`: ranges, ports, lists, CIDR, brackets, zones, malformed IPv6, host names, `0.0.0.0`, `::`, `::ffff:0.0.0.0`, injection attempts, hex and decimal IPv4 forms, leading zeros, Arabic-Indic digits; unknown kinds. The kind decides: an address of the other kind is not guessed at.
- `the_masked_form_is_the_one_of_the_contract`: the address is parsed, the last five groups zeroed and printed in the shortest form (as the panel does it), not cut out of the text (`2001:0:0:1::5` -> `2001::`); IPv4-mapped input masks as IPv4; email gives `[erased]`; masked addresses are their own replacement.

Exact matching:

- `an_ipv4_address_is_found_where_it_stands_as_an_address`: access and error log lines, Postfix, Dovecot, sshd, UFW, `::ffff:` form, URLs with ports, fail2ban, end of sentence, reverse names, commas, tabs.
- `an_ipv4_address_is_not_found_inside_a_longer_one`: the list of longer or other addresses and version-like strings. Every one of the `203.0.113.5` cases is another address: the dot is not "any character". A rejected hit does not hide a real one later in the line, and erase replaces only the real one.
- `an_ipv6_address_is_found_in_every_spelling`: brackets, UFW's expanded form, uppercase, uncompressed, partly compressed, leading zeros, trailing sentence punctuation, `addr:` prefix, after a zone-suffixed address, after a time. An address with an IPv4 tail, as inet_ntop prints some of them (`64:ff9b::203.0.113.5`).
- `an_ipv6_address_is_not_found_inside_another_one`: longer, prefixed or different addresses, MAC addresses, times; `::1` is not found in `2001:db8::1` or `10:00:01`.
- `an_ipv4_mapped_address_is_the_ipv4_address`: nginx on a dual-stack socket logs an IPv4 visitor as `::ffff:a.b.c.d`; it is found and erased to `::ffff:203.0.113.0`. Asked for in its IPv6 form, it is the same subject.
- `an_email_address_is_found_plain_and_percent_encoded`: mail logs, any case, query strings with `%40`, `%3A` before it, paths, sentence end, separators; a `+` address in its `%2B` / `%2b` / literal `+` spellings, and it does not match the address without the tag.
- `an_email_address_is_not_found_inside_another_one`: longer local parts, longer domains, encoded neighbours, subdomains. The dots of the address are dots (`j.ne@` does not match `jane@`, `example.com` does not match `exampleXcom`).
- `erase_replaces_the_subject_and_only_the_subject`: IPv4, IPv6 (bracketed expanded spelling becomes `[2001:db8:85a3::]:443`) and email cases. The count is lines, not occurrences. Twice is harmless (a second erase changes nothing). Bytes that are not UTF-8 pass through untouched.
- `matching_lines_are_counted_once_each`.

Escaping:

- `the_journal_pattern_is_escaped`: `pcre_escape` cases; IPv4, IPv6 (short and expanded) and email (three spellings) patterns. Every character a validated value can have comes out escaped or alphanumeric.
- `email_spellings_cover_query_strings`, plus `v6_expanded`.

Samples:

- `samples_are_one_clean_line_of_at_most_500_characters`: tabs, escapes, CR/LF, NUL, DEL; bidi and line-separator characters; invalid UTF-8 becomes U+FFFD; exactly 500 kept, 501 cut to 500 with `…`; wide characters; an 8 MiB line. Control characters do not count towards the limit.

Log files:

- `log_names_and_their_rotations`: numbered, dated, gzip and other-compressed rotations; erase copies, backups, `~`, `.tmp`, `.old`, misplaced `.gz` are not logs; `Bases` matching; `is_error_log`.
- `reading_stops_at_the_byte_limit_and_at_the_deadline`: all of it, in pieces that end at a line end; the byte limit; the deadline; the caller has seen enough; a last line without a line end, and a "line" longer than `MAX_LINE`.
- `nginx_dir(name, per_file)`: a directory with `access.log` (newest), `access.log.1`, `access.log.2.gz`, `error.log`, and things that are not logs (`notes.txt`, `.access.log.swp`, a symlink). Every access log has `per_file` lines of the subject among others.
- `a_search_reads_current_and_rotated_logs_newest_first`: the newest file's last line comes first; the neighbour address (`203.0.113.8`) is not this one; a partial email (`ane@`) is not found. With fewer than twenty in the newest file, older files fill up, in order.
- `a_search_says_when_it_did_not_read_everything`: the byte limit ends it inside the first file ("3 older files not read to the end"); the deadline; a broken archive and a format that is not read are reported while the rest still is; a directory that is not there is an empty source with a note; masking in new lines is mentioned where it matters (IP and masking on) and not otherwise.
- `erase_rewrites_logs_in_place_and_keeps_owner_mode_time_and_line_count` (Linux): owner (when run as root, uid 33 gid 4), mode and mtime are kept for plain and gzip files, line counts match, only the subject changes; nothing else in the directory was touched (error log inode, `notes.txt`, `.access.log.swp`); no copies left. A second time finds nothing and rewrites nothing (inodes unchanged). The error log is its own source. An email in the query string is erased in all three files.
- `erase_leaves_alone_what_it_cannot_rewrite_safely` (Linux): a process that is not nginx (`sleep`) has the live log open for writing, and there are broken and unsupported archives; the two files that could be rewritten were, the others are named in the detail and left byte- and inode-identical; once the writer is gone the same call finishes the job. Sources that are not erasable, unknown ones (an escape sequence in the id is stripped), and a masked address. A leftover copy from an agent that was stopped mid-erase goes. In a directory others can write to (`0o777`) nothing is rewritten; back at `0o755` it works.
- `fake_nginx(dir, log, stubborn)`: a stand-in for nginx: a copy of `/bin/sh` named `nginx` that appends numbered lines to `log`, some ten thousand a second, until it is stopped, and reopens the log by name on USR1 unless `stubborn`.
- `requests_logged(log)`: the request numbers in the log, and how many lines have the masked address. Every number from 1 to the last must be there exactly once, and no line may be torn.
- `a_log_that_is_being_written_loses_no_line_when_it_is_rewritten` (Linux): let it get going, then erase under it three times; no line lost or doubled, no "had not reopened" note; `changed` is exactly the lines that now have the masked address (the one old line and the requests).
- `a_writer_that_does_not_reopen_is_followed_until_it_lets_go` (Linux): with a 300 ms reopen wait the note starts "nginx (pid" and says "had not reopened access.log after 0 s"; the writer still writes to the old file and its lines keep arriving in the live log; after it stops, the old file is let go (within 20 s); everything that went through the erase or the follower is masked.

The journal:

- `JOURNAL`: `journalctl -o short-iso -r` output as a server has it, newest first.
- `journal_lines_are_sorted_by_the_service_that_wrote_them`: `journal_class` cases (`sshd-session` is SSH, `postfix/smtps/smtpd` is mail, `sudo` mentioning sshd is other, continuation lines are `None`). For `203.0.113.5`, `.55` and `.50` are other addresses: counts (2, 2, 3). The second line of an app's message belongs to that app. Source ids and notes. For the email: (3, 0, 1) and no SSH source; the panel agent's own line is under other. A journal that could not be read to the end says so on each source.
- `a_command_is_read_line_by_line_within_its_limits`: long lines are cut, the count is honoured, the rest is not waited for; the deadline; an exit code and what it said on stderr; a missing command is an error.

fail2ban, mail, tasks:

- `fail2ban_status_output_is_read_for_one_address`.
- `fail2ban_database_records_are_read_for_one_address`: the tables as fail2ban 1.0 creates them (`server/database.py`); per-jail lines, prefix and injection-looking input find nothing, a missing database is an error.
- `queued_mail_is_matched_by_sender_and_recipient`: sender in any case, recipient, original recipient; partial addresses, domains, non-JSON and empty JSON do not match.
- `a_maildir_and_its_trash_entry_are_found_by_address`: an address no mailbox here can have has no maildir to look for; `folder_usage` does not follow links and stops at the entry cap; `human_size`; trash entries match only the exact maildir path (not `maryjane`, not a subfolder), newest first, a broken `meta.json` is skipped, the note says 30 days.
- `tasks_db(dir)`: a `panel.db` with `tasks` and `settings` (`privacy.log_ip = masked`) and three tasks (succeeded, running, failed).
- `task_logs_are_searched_and_erased_in_finished_tasks_only`: newest task first, and within a task its last line first; erase changes the succeeded task and reports the running one; again, only the running task still has it; once it has finished it is erased; email erase; nothing left. A database that is not there is a note, not an error.
- `sentences_and_outcomes_read_as_text`: `sentence` cases; an outcome with a problem. The erasable sources are the ones erase handles: `nginx_access`, `nginx_error`, `task_logs`.

The handlers:

- `state(dir)`: an `AppState` over `tasks_db`, with a MariaDB URL where nothing listens (`127.0.0.1:1`), so the mail database cannot be read.
- `a_search_answers_for_every_source_whatever_the_server_has`: on a machine with no mail database, no journal, no fail2ban and whatever `/var/log` holds, every source still answers. Pins the source order for IP and email, that notes and labels are set, samples never exceed the count, `erasable` matches `SOURCES`; `privacy.log_ip` is `masked` in this `panel.db` so the masking note appears, and `full` or a missing row turns it off. The mailbox source is truncated with "could not be read". The JSON has exactly the fields of the contract: `count`, `erasable`, `id`, `label`, `note`, `samples`, `truncated`. A value that is not one address is a 400 (`Invalid`) before anything is read, for search and for erase. Erase acts on the sources it is given and on nothing else (duplicates dropped, unknown and non-erasable ones refused); no sources means no results.

Against the real thing (`cargo test -- --ignored`):

- `access_lines(tag, lines, from)`: `lines` access log lines of about a hundred bytes; every fourth is from `from`.
- `large_logs_are_searched_and_rewritten_within_the_limits` (ignored, slow: 1.2 million log lines searched and rewritten within the limits; `cargo test --release -- --ignored`): three files of 400,000 lines (one gzip with an IPv6 subject); searches finish within `SEARCH_SOURCE_LIMIT` with exact counts, erases within `ERASE_SOFT_LIMIT`, a second erase changes nothing, line counts and the gzip's mtime are kept.
- `get(port, path)`: a minimal HTTP/1.0 GET returning the status.
- `Nginx`: nginx as these tests run it. When a test fails with it still running, the master is asked to stop first (SIGTERM, up to 3 s): killed outright, it would leave its workers behind.
- `start_nginx(dir, old)`: a real nginx (a master and two workers that are not root, `user www-data`) with its logs in `<dir>/logs`, which already hold three files of old lines, owned 33:4 with mode `0o640` as Ubuntu's nginx and logrotate leave them.
- `Clients`: four clients that ask for `/hit/<id>`, and every tenth time for `/missing/<id>` (a 404 and an error log line), until `stop` is set. `Clients::finish`: the ids nginx answered for, sorted, `/hit/` and `/missing/`; every request must have been answered, and more than 2000 must have been made.
- `quit`: QUIT, so nginx finishes what it is doing and writes its last lines. `all_text(logs, errors)`: the text of every log in `logs` whose name `errors` selects. `ids_after(text, marker, end)`: the ids after `marker` in the lines of `text`, sorted (the warmup request left out).
- `a_running_nginx_loses_no_line_when_its_logs_are_rewritten` (ignored; needs nginx and root): a real nginx serves requests while its access log and its error log are rewritten under it, five rounds. Every request it answered is in the log afterwards, once, and erase reports exactly the lines it changed. No nginx process is left writing to a file that has no name (no `(deleted)` fd under the log directory). The old lines are at the top, in their order, the address masked. What erase reports is what the files show (access: masked lines plus the rotated files' masked lines; error: masked lines, at least one). Owner and mode as before, for nginx's workers and for logrotate.
- `rotation_during_an_erase_loses_no_line` (ignored; needs nginx, logrotate and root): the same with logrotate rotating the logs six times (create, delaycompress, USR1 in postrotate, as Ubuntu's nginx package has it) while they are rewritten. An erase may find a file rotated away under it and say so ("was rotated while it was being rewritten"); no line may be lost, and none may report "had not reopened". With nothing rotating any more, one more erase leaves no trace of the address.
- `a_real_journal_is_searched_through_journalctl` (ignored; needs `PRIVACY_TEST_JOURNAL`): names a journal directory that a real journald wrote (one started by hand in `unshare -m`, with a tmpfs on `/run` and the directory bound on `/var/log/journal`), fed with `systemd-cat -t` with these lines (tag, message):

  ```
  sshd           Failed password for root from 203.0.113.5 port 40022 ssh2
  sshd           Failed password for root from 203.0.113.55 port 40023 ssh2
  sshd           Disconnected from authenticating user root 203.0.113.5 port 40022 [preauth]
  sshd           Failed password for root from 2001:db8::1 port 40022 ssh2
  sshd           Failed password for root from 2001:db8::12 port 40022 ssh2
  kernel         [UFW BLOCK] IN=eth0 OUT= SRC=2001:0db8:0000:0000:0000:0000:0000:0001 DST=2001:0db8:0000:0000:0000:0000:0000:0002 LEN=40
  kernel         [UFW BLOCK] IN=eth0 OUT= SRC=203.0.113.5 DST=198.51.100.1 LEN=40 PROTO=TCP SPT=4 DPT=23
  postfix/smtpd  connect from unknown[203.0.113.5]
  postfix/smtpd  connect from unknown[203a0b113c5]
  postfix/lmtp   4AB12C3D4E: to=<jane@example.com>, orig_to=<sales@example.com>, status=sent (250 2.0.0 <jane@example.com> Saved)
  postfix/lmtp   4AB12C3D4F: to=<maryjane@example.com>, status=sent
  postfix/lmtp   4AB12C3D50: to=<Jane+News@Example.com>, status=sent
  postfix/lmtp   4AB12C3D51: to=<janeXexample.com>, status=sent
  dovecot        imap-login: Login: user=<JANE@example.com>, method=PLAIN, rip=203.0.113.5, lip=198.51.100.1, TLS
  myapp          GET /unsubscribe?email=jane%40example.com from 203.0.113.5
  myapp          GET /unsubscribe?email=jane%2Bnews%40example.com
  myapp          nothing to see
  ```

  It checks: `203.0.113.55` and `203a0b113c5` are in the journal too and are not counted, giving (2, 2, 2); the compressed and the kernel's spelling of `2001:db8::1` are found and `2001:db8::12` is another address, (0, 1, 1); the email in any case and percent-encoded, but not `maryjane@`, `jane+news@` or `janeXexample.com`, (2, 0, 1), and `jane+news@` gives (1, 0, 1); nothing found is not an error; a journal that is not there is a note on the sources ("the journal could not be read: "); the deadline ("time limit").
- `the_real_mail_queue_is_searched_through_postqueue` (ignored; needs `PRIVACY_TEST_QUEUE=1`): Postfix's queue holds a message from jane@example.com to bob@slow.example (`sendmail -f`, Postfix stopped); found by sender and recipient, not by a partial address.
- `mailboxes_and_forwarders_are_found_in_a_real_mail_database` (ignored; needs `PRIVACY_TEST_MARIADB_URL`, a MariaDB that is only this test's, with a scratch data directory and socket; the `mail` database is created the way the agent creates it): one mailbox and three forwarders (source or destination, including a catch-all `@example.com`); a forwarder's target that has no mailbox here; SQL wildcards and quotes in an address are only characters; the whole report with the database there.
