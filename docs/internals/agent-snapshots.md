# Agent: server snapshots

This is the per-file reference for the agent's server snapshot module (`agent/src/snapshot/`) and for `agent/src/validate.rs`. It holds what the source comments used to say before they were removed from the code: purpose, contracts, exact values, failure modes and what each test pins. `docs/INTERNALS.md` is the overview; read it first for how these files fit into the panel.

## `agent/src/snapshot/archive.rs`

Writing and reading the snapshot stream: tar -> zstd -> age -> file. Everything here is blocking I/O; the export runs it in `spawn_blocking`. Memory stays flat whatever the size, because each layer streams.

### `Sink<W>`

The writer stack: a zstd `Encoder` over an age `StreamWriter` over a `format::HashWriter<W>` over the file.

### `TreeStats`

Totals of one section as written: `bytes`, `files`, `skipped`, `changed`, and `notes`, the first few paths worth telling the operator about. `MAX_NOTES` is `20`; `TreeStats::note` drops notes past that count.

### `Names`

uid/gid -> name cache, each looked up once (`nix::unistd::User::from_uid` / `Group::from_gid`). The names go into the tar headers because the import maps owners by name, not number: `apps`, `_rspamd` and the /users accounts have other numbers on another server.

### `fs_entry`

Where a path on disk goes in the archive: `fs/<path without its leading slash>`.

### `SnapshotWriter`

- `sqlite_staging`: scratch folder for consistent SQLite copies; `None` copies them raw. Set by `copy_sqlite_via`.
- `new`: builds the stack. zstd level `3` with `include_checksum(true)`; multithreaded only when `threads > 1`. tar uses `HeaderMode::Complete` and `follow_symlinks(false)`.
- `written`: bytes written to the file so far (after compression and encryption), from the `HashWriter`'s shared counter.
- `written_counter`: the same count as an `Arc<AtomicU64>`, readable while a tree is being appended (the export's progress and free space check read it from inside the `append_tree` callback).
- `append_bytes`: a generated file (manifest, README, `system/*.json`): a GNU header, regular file, mode `0600`, uid/gid `0`, user and group `root`, mtime now.
- `append_staged`: a staged file (a dump, `panel.db`) under `archive_path`. It is ours and nobody writes it any more, so its size is final (taken from the open file's metadata). Same `0600` root header, mtime from the file. Read through a 256 KiB `BufReader`.

### `SnapshotWriter::append_tree`

Appends one root of a section as `fs/<path>` entries, walking it with `plan::walk`. A file that cannot be read is skipped and noted, never an error: only failing to WRITE the snapshot (a full disk) stops it. `progress` is called with the bytes copied so far in this section; it returns an error to stop the export (the export uses this for the free space check).

- `sqlite_siblings` holds the `-wal` / `-shm` / `-journal` paths of a database that was copied consistently; when the walk reaches one of them it is skipped (and removed from the set). This relies on `plan::walk` visiting a database file before its siblings (name order).
- `Found::Dir` and `Found::Symlink` count as entries in `files`; an unreadable link is skipped with the note `skipped <path> (link unreadable: <e>)`.
- `Found::Special` (socket, fifo, device) is counted in `skipped` without a note.
- `Found::OtherFilesystem` is skipped with the note `not copied: <path> is on another filesystem`.
- `Found::Unreadable` is skipped with the note `skipped <path> (<e>)`.
- The first write error ends the walk (the visitor returns false) and is returned.

### `SnapshotWriter::header`

Header from metadata: mode `& 0o7777`, numeric uid/gid, mtime, size 0, plus the user and group names from `Names` when they resolve.

### `SnapshotWriter::append_file`

- The file is opened with `O_NOFOLLOW | O_NONBLOCK`: a file swapped for a link after the listing is not followed to wherever it points. A file gone since the listing (`NotFound`) is silently skipped; any other open error is skipped and noted.
- The header is built from the open file's metadata, not the listing's: that is the size the copy below delivers, whatever happens to the file meanwhile. The listed metadata is deliberately unused. If the open handle is not a regular file it is skipped.
- When SQLite staging is on and the file starts with the SQLite magic (`is_sqlite`), it tries `sqlite_copy`; on success the copy is appended in the file's place (`append_file_copy`), the copy is removed, and on a successful append the `-wal`, `-shm` and `-journal` siblings are added to `sqlite_siblings` so they are not copied.
- Otherwise the content is streamed through `ExactReader` with exactly the opened size. If the reader came up short or hit a read error, `changed` is bumped and the note says `<path>: read error: <e>; the copy is padded to its size` or `<path>: it shrank while being copied; the copy is padded to its size`. Otherwise (the reader delivered the whole file), if the file's size or mtime (seconds and nanoseconds, via `symlink_metadata`) changed after the copy, `changed` is bumped with `<path> changed while being copied`. A copied file adds its size to `bytes` and one to `files`; `progress` is called after each regular file.

### `SnapshotWriter::sqlite_copy`

A consistent copy of a live SQLite database via `VACUUM INTO` a `sqlite-<uuid>.db` in the staging folder, opened `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` with a 5 second busy timeout. Returns `None` to copy the file as it is: not a database after all, encrypted, or a WAL database without its `-shm` that a read-only open cannot use. A failed `VACUUM INTO` removes its partial target.

### `SnapshotWriter::append_file_copy`

`copy` stands in for `path`: the archive entry gets the copy's bytes and size, but the original's owner, mode and time (header built from the original's metadata).

### `SnapshotWriter::finish`

Ends the tar stream, the zstd frame and the age stream, in that order (age's `finish` writes the last chunk, which is what lets a reader tell a complete file from a cut one). Returns the file writer, the bytes written and their sha256 (from `HashWriter::into_parts`).

### `is_sqlite`

Reads the first 16 bytes with `read_at` and compares them to `SQLite format 3\0`.

### `ExactReader`

Delivers exactly `size` bytes: what the file holds up to its size when it was opened, zeros for whatever has gone since. A tar entry's header promises a size; delivering fewer or more bytes would corrupt every entry after it. Once a read returns 0 or fails (an error other than `Interrupted`, which is retried), `short` is set, the error is kept in `error`, and every later read fills with zeros until `remaining` is 0. Reads never go past `remaining`, so a file that grew is cut at its opened size.

### Reading: `SnapshotArchive`, `open`

`SnapshotArchive<R>` is a `tar::Archive` over a zstd decoder over a buffered age `StreamReader`. `open` opens a snapshot for reading; a wrong passphrase fails here (from `format::decrypt_reader`).

### `read_manifest`

Returns the manifest, which is the first entry; reads only the start of the file. Refusals (all `OpenError::NotASnapshot`): an empty archive (`it is empty`), a first entry that is not `manifest.json`, a manifest larger than 16 MiB (`16 * 1024 * 1024`), unparseable JSON, or a `kind` other than `format::KIND`.

### `verify`

Reads the whole file through every layer (a full check: the age chunks' tags, the zstd checksum, the tar framing) and returns the index, which is the last entry. A cut, damaged or altered file fails here. It is accepted only when the last entry is `index.json` and the index says `completed`; otherwise `it is incomplete (no index at its end)`.

### Tests

- `build_tree` makes an empty folder, a 120-character folder name with a file inside (long names), an empty file, a `0600` file `secret`, a file with a non-UTF-8 name (`odd-\xff-name`), a symlink, a fifo, and a WAL-mode SQLite database `app.db` whose connection is leaked with `mem::forget` to keep the WAL open like a running app.
- `write_snapshot` writes manifest, the tree (with SQLite staging, threads `2`, work factor `10`), and a completed index.
- `round_trip_keeps_tree_and_skips_specials`: the byte count and sha256 returned by `finish` match the file on disk; the fifo is counted as skipped; the staging folder is empty afterwards; `read_manifest` and `verify` pass; unpacking keeps contents, the `0600` mode, the empty file, the link target, the empty folder, the long path and the non-UTF-8 name; the fifo is not restored; the live WAL database came out whole (its row reads `42`) without its `-wal` file.
- `wrong_passphrase_cut_and_flipped_files_are_refused`: a wrong passphrase gives `OpenError::Passphrase`; a file with its last 100 bytes cut does not verify; a file with one bit flipped in the middle does not verify.
- `exact_reader_pads_a_file_that_shrank`: 3 bytes read as size 6 come out as `abc\0\0\0` with `short` set; 6 bytes read as size 3 come out as `abc` with `short` unset.

## `agent/src/snapshot/dumps.rs`

The databases of a server snapshot, dumped into the export's staging folder before the archive is written.

Not one `--all-databases` dump: that one carries the `mysql` schema, and replaying it on another server would replace that server's own `pdns` and `mail` accounts, whose passwords live in its PowerDNS, Postfix and Dovecot configuration. So the dump is: the operators' accounts and grants, one dump per operator database, and the panel's `pdns` / `mail` schemas as data only.

### `Staged`, `Dumps`

`Staged` is one staged file and where it goes in the archive (`archive_path`). `Dumps` collects the staged files plus the MariaDB database names, the count of MariaDB accounts written and the PostgreSQL database names (the export copies these into the manifest's inventory).

### `dump_all`

MariaDB, then PostgreSQL, then panel.db.

### `dump_mariadb`

- Accounts and grants go to `mariadb-users.sql` (archive `db/mariadb/users.sql`, mode `0600`), starting with the line `-- MariaDB accounts and grants (vps-panel server snapshot)`. Left out: MariaDB's own accounts and the panel's service accounts (`databases::is_reserved_user`, `RESERVED_USERS`), and roles (`is_role = 'Y'`), because roles have no `CREATE USER`. The query reads `IFNULL(is_role, 'N')` and falls back to `SELECT User, Host` without the column when it fails. Per account: `SHOW CREATE USER` (made idempotent by `if_not_exists`) then every `SHOW GRANTS` line, each ending in `;`. An account whose `SHOW CREATE USER` fails is skipped with a task log line.
- Each database from `SHOW DATABASES` that is not reserved (`databases::is_reserved_db`) is dumped to `mariadb-<file_safe name>.sql.zst` (archive `db/mariadb/<file_safe name>.sql.zst`) with `mariadb-dump --single-transaction --quick --lock-tables=0 --routines --events --triggers --hex-blob --databases <db>`.
- The panel's DNS and mail data, `pdns` and `mail`, rows only, when the schema exists: the importing server has the schemas already (made by its installer, with its own accounts), and a newer schema there still takes these rows because column names are spelled out. Flags: `--single-transaction --quick --lock-tables=0 --no-create-info --complete-insert --skip-triggers --hex-blob <schema>`; file `<schema>.data.sql.zst`, archive `db/mariadb/<schema>.data.sql.zst`.

### `if_not_exists`

`CREATE USER` -> `CREATE USER IF NOT EXISTS`, so loading the accounts twice (a resumed import) does not stop at the first one. The prefix check is case-insensitive; a statement already saying `IF NOT EXISTS`, or not a `CREATE USER`, is returned unchanged apart from its leading whitespace being trimmed. Used by the import too (`pub(crate)`).

### `role_grant`, `without_role_grants`

MariaDB roles are not moved, so a line that grants one (``GRANT `role` TO ...``, `SET DEFAULT ROLE`) would stop the whole accounts file. The export leaves such lines out with a log line, the import takes them out of older snapshots and notes that access through a role must be given again.

### `file_safe`

A database name as a file name, since names may hold almost anything: ASCII letters, digits, `_` and `-` stay; every other byte becomes `%XX` (uppercase hex).

### `dump_to_zst`

`cmd args | zstd > out`, root-only, failing when either side fails: runs `bash -c 'set -o pipefail; umask 077; out="$1"; shift; "$@" | zstd -q -3 -T0 -c > "$out"'` with the output path and command as positional arguments (never interpolated into the script).

### `dump_postgres`

Skipped when `systemctl is-active --quiet postgresql` fails. Roles: `runuser -u postgres -- pg_dumpall --roles-only`, filtered by `filter_pg_roles`, to `postgres-roles.sql` (archive `db/postgres/roles.sql`, `0600`). Databases: `SELECT datname FROM pg_database WHERE datallowconn AND NOT datistemplate ORDER BY datname`, minus `postgres::is_reserved_db`. Each is dumped with `pg_dump -Fc --create` to `postgres-<file_safe>.dump` (archive `db/postgres/<file_safe>.dump`) under `umask 077`: `-Fc` is compressed and restorable table by table, and `--create` carries the database itself (owner, encoding, settings).

### `filter_pg_roles`

`pg_dumpall --roles-only` output without the roles PostgreSQL makes itself (`postgres`, `pg_*`, via `postgres::is_reserved_user`): the importing server has them already, and re-creating `postgres` fails. Every other line is kept as is, including `GRANT` lines and `SET` lines.

### `role_of`

The role a `CREATE ROLE ` / `ALTER ROLE ` / `COMMENT ON ROLE ` line is about. A quoted name is `"name"` with `""` for a quote inside; an unquoted one ends at a space or `;`.

### `dump_panel`

A consistent copy of panel.db (`VACUUM INTO` through the shared connection, staged as `panel.db`, archive `panel/panel.db`, mode `0600`) without what only means something here: the tables `sessions` (signed-in sessions), `login_attempts` (addresses) and `tasks` (task logs) are emptied, then the copy is vacuumed. A table an older panel never had is fine (the `DELETE` error is ignored).

The My Networks identity, `node-identity.key` next to `panel_db_path`, is staged too when it exists (archive `panel/node-identity.key`, `0600`): carried so a server that REPLACES this one can keep its place in its networks. The import only takes it when told so (`ImportReq.replaces_old`).

### Tests

- `create_user_becomes_if_not_exists`: the rewrite, and that an existing `IF NOT EXISTS` is left alone.
- `postgres_roles_without_the_builtin_ones`: `CREATE ROLE postgres`, `ALTER ROLE postgres` and `COMMENT ON ROLE pg_monitor` go; `shop`, a quoted `"Odd ""Name"` role, the `GRANT pg_read_all_data TO shop` line and the leading `SET` line stay.
- `database_names_as_file_names`: `shop_db-1` unchanged, `a/b.c` -> `a%2Fb%2Ec`, and two different non-ASCII names do not collide.

## `agent/src/snapshot/export.rs`

Making a server snapshot: the export task, the size estimate and the clean-up after an interrupted export.

### Constants

- `MIN_FREE_BYTES` = 1 GiB (`1024 * 1024 * 1024`): what must stay free on the disk while a snapshot is written, the same floor an upload keeps (`files.rs` `MIN_FREE_BYTES`).
- `SPACE_CHECK_EVERY` = 256 MiB: free space is looked at again after this much has been written.
- `PROGRESS_EVERY` = 10 seconds: one progress line per this long.

### `paused_marker`

`<SNAPSHOT_DIR>/.paused.json`: the containers frozen for the copy of their volumes. Written before the first `docker pause`, removed after the last `docker unpause`; an agent that dies in between unpauses them when it starts again (`startup_cleanup`).

### `ExportReq`

`passphrase`; `include_drive` (default false); `pause_docker` (default true, via `yes`).

### `refuse_overlap`

A snapshot or a restic backup at the same time would race for the disk and the dumps, so an export is refused while any live task has the prefix `snapshots.` ("a server snapshot is already being made, pulled or imported") or `backups.` ("a backup or restore is running; wait for it to finish"). The import and pull (milestones 2 and 3 of the snapshot work) use the same task kinds and call this too.

A server reset counts too ("a server reset is running"). The tasks are made with `create_alone`, so the check and the start are one step.

### `start`

Checks the passphrase (`format::check_passphrase`), refuses overlap, makes `SNAPSHOT_DIR` private, creates task `snapshots.export` and returns its id at once. The task works in staging folder `<SNAPSHOT_DIR>/.staging-<task id>`, which is removed at the end whatever happens. If the task handle came back as `None`, it went down with a panicked writer thread and its `Drop` already marked the task failed; only a tracing error is logged.

### `run`

`prepare` in async land, then `write_snapshot` in `spawn_blocking`, then `publish`. A writer error or a panic removes the `.part` file.

### `Job`, `Written`

`Job` is everything the blocking writer needs, gathered in async land (paths, manifest, system files, staged dumps, sections, excludes, containers to pause, estimated total, inventory notes). `Written` is the result: size, sha256 and the index.

### `prepare`

Gathers the inventory, plans the sections, estimates their size and the databases' size, computes `need_bytes` and compares it to free space on `SNAPSHOT_DIR`; logs `about X of files and Y of databases; Z needed on the disk, W free`. Too little space is a `Conflict`, with the hint "(leaving Drive out makes it smaller)" when Drive was included; unknown free space does not block. Then dumps the databases, names the file (`format::stem_for(panel_host, now)`, final `<stem>.vpssnap.tar.zst.age`, written as `<that>.part`), fills the inventory's database fields from the dumps, and builds the manifest: `crypto.scheme` `age-scrypt`, `log_n` `format::LOG_N`, `compression` `zstd-3`; `options.paused_containers` only when `pause_docker`. The estimated total is the files' estimate plus the staged dumps' real sizes.

### `need_bytes`

The disk the snapshot needs: the files compress (0.9 is a careful guess), the database dumps exist twice for a while (staged, then in the file; counted as 0.6 of the databases' size), and the floor stays free: `files / 10 * 9 + databases / 10 * 6 + MIN_FREE_BYTES + 1 GiB`.

### `write_snapshot`

- Opens the `.part` with `create_new` and mode `0600`. zstd threads: available parallelism minus one, clamped to 1..=4. Output through a 1 MiB `BufWriter`. SQLite staging goes to the job's staging folder.
- Order of entries: `manifest.json`, `README.txt`, the `system/*.json` files (each hashed into the index), the staged dumps (each hashed with `format::hash_file` into the index before it is appended), the sections, then `index.json`.
- After each dump is in the file its staged copy is removed at once, which keeps the disk the export needs closer to one copy.
- Sections: the `docker` section is wrapped in a `Pauser` when there are containers to pause; they are unpaused right after that section. During each tree, the progress callback updates the done count and, every `SPACE_CHECK_EVERY` bytes written, checks free space; under `MIN_FREE_BYTES` it stops with "the disk is nearly full (X free); the snapshot was stopped before it filled it".
- Per section a log line `<title>: <bytes> in <n> entries[, k skipped][, k changed while copied]` plus each note indented; notes go into `index.warnings` prefixed `<section id>: `; a `SectionDone` goes into `index.sections`. Inventory notes are the first warnings.
- After the index: `finish`, unwrap the `BufWriter`, `sync_all` the file, rename `.part` to the final name, then `sync_all` the `SNAPSHOT_DIR` directory so the rename is durable.

### `publish`

Writes the sidecar `<stem>.json` (mode `0600`) with `origin` `local`, then logs the file name, size and sha256, and when there were warnings, that many notes about files that changed while copied or could not be read.

### `Progress`

Logs `progress 34% | 4.2 GiB of 12.3 GiB | Apps | 85 MB/s | file <written>` once per `PROGRESS_EVERY`. The percentage is capped at 99; the rate uses at least one second of elapsed time. The `_section_bytes` argument is unused.

### `Pauser`

Freezes containers while their volumes are copied (a database inside one would otherwise be copied mid-write), and always thaws them. `pause` writes the marker first, then runs `docker pause` per container; one that cannot be paused is logged ("its volumes are copied live") and left running. `unpause` thaws and logs `running again: ...`. `thaw` runs `docker unpause` per paused container and removes the marker. `Drop` thaws when `unpause` was never reached (an error or a panic in between).

### `startup_cleanup`

At agent start: containers a died export froze (listed in the marker) are unpaused and a warning names them; the marker is removed; `.staging-*` folders and `*.part` files in `SNAPSHOT_DIR` are deleted (half-written snapshots of an export that died with the agent). Pulled files in `incoming/` stay: a pull resumes them.

The same for transfers (`transfer::source::startup_cleanup`), and leftover copies of a personal data erase are looked for (`privacy_subject::leftover_copies_loop`).

### `ensure_private_dir`

Makes the folder mode `0700`, owned by root (0:0), creating it if needed and fixing it if it exists. Used for `SNAPSHOT_DIR`, the staging folder and `INCOMING_DIR`.

### Estimate: `SectionEstimate`, `Estimate`

`Estimate` has the per-section sizes, `database_bytes`, `total_bytes` (files plus databases), `need_bytes`, `free_bytes` (None when unknown), `fits` (true when free space is unknown) and `drive_bytes`: the Drive section's size even when it is left out, for the Drive toggle in the UI.

### `estimate_sections`, `database_bytes`

`estimate_sections` runs `plan::estimate` per section in `spawn_blocking`. `database_bytes` sums MariaDB `data_length + index_length` over every schema but `information_schema`, `performance_schema`, `mysql` and `sys`, plus, when PostgreSQL is active, `SUM(pg_database_size(datname))` over databases that allow connections.

### `estimate`

Walks everything a snapshot would hold, so the result is kept for 5 minutes (300 s) in a process-wide `OnceLock<Mutex<...>>`. That cache is a single slot (time, `include_drive`, estimate): it is reused only for a request with the same `include_drive`, and a request with the other value computes afresh and replaces it. A cache hit refreshes only `free_bytes` and `fits`. It always plans with Drive included so `drive_bytes` is known, then drops the `drive` section when not asked for. Free space is read on `SNAPSHOT_DIR`, falling back to `/var/backups` (the folder may not exist yet).

### `readme`

The `README.txt` inside every snapshot: how to open it without the panel (`apt install age zstd`, then `age -d FILE.vpssnap.tar.zst.age | zstd -dc | tar -xpf - -C /root/snap`), what each entry is and how to load it by hand (`mariadb < users.sql`, `zstd -dc NAME.sql.zst | mariadb`, `runuser -u postgres -- psql -f roles.sql`, `pg_restore --create -d postgres NAME.dump`), and that the file holds every password and key of the server and should be deleted when the move is done.

### `human`

Sizes in B, KiB, MiB, GiB, TiB with one decimal; plain bytes as `<n> B`.

### Tests

- `need_counts_the_floor_and_both_copies_of_dumps`: nothing needs 2 GiB; 10 GiB of files needs 9 + 2 GiB; 10 GiB of databases needs 6 + 2 GiB.
- `human_sizes`: `512 B`, `1.5 KiB`, `3.0 GiB`.

## `agent/src/snapshot/format.rs`

The server snapshot file: names, the manifest and index it carries, and the age layer around it.

A snapshot is `tar` -> `zstd` -> `age` (scrypt passphrase). Each layer is a standard format, so a snapshot can be opened without the panel: `age -d f | zstd -dc | tar -xpf -` (`README.txt` inside says the same). The first tar entry is `manifest.json`, the last one `index.json`.

### Constants

- `KIND` = `vps-panel-server-snapshot`: what `manifest.kind` says, so another tar.zst.age is never taken for one.
- `FORMAT` = `1`: the layout version. Readers accept every format up to their own; fields added later are optional (`#[serde(default)]`, on every struct here) and need no new number.
- `EXTENSION` = `.vpssnap.tar.zst.age`.
- `SNAPSHOT_DIR` = `/var/backups/vps-panel-snapshots`: root-only. Never inside Drive (the Files page could hand it out around the audited download) or the restic repository (operators copy that to other machines).
- `INCOMING_DIR` = `/var/backups/vps-panel-snapshots/incoming`: snapshots pulled from another server, waiting to be imported.
- `LOG_N` = `18`: the scrypt work factor (2^18, what the age CLI picks on a typical machine: about a second and 256 MiB to open). `MAX_LOG_N` = `20`: a reader accepts up to this, so a crafted file cannot ask for hours of work and gigabytes of memory.
- `MANIFEST` = `manifest.json`, `INDEX` = `index.json`.

### `Manifest` and its parts

- `PanelInfo.commit`: the full commit of the panel that wrote the file. `PanelInfo.dirty`: the panel's source had local changes, so the commit alone does not say what wrote the file.
- `SourceInfo`: hostname, panel host, IPv4 and IPv6 of the old server.
- `Platform`: OS id and version, arch, and the MariaDB, PostgreSQL, Node and Docker versions (None when absent).
- `ExportOptions.include_drive`; `ExportOptions.paused_containers`: containers frozen while their volumes were copied.
- `CryptoInfo`: `scheme`, `log_n`, `compression`.
- `Inventory`: what the server hosted, for the import preview. The import itself reads the database dumps, panel.db and `system/*.json`, not this. `foreign_services`: services set up by hand (a unit in `/etc/systemd/system` no package and no panel feature made); their program, settings and data are unknown to the panel, so they are not moved; the import names them.
- `SectionInfo`: id, title, paths and the estimate (`est_bytes`, `est_files`).

### `Index`

The last entry: what was actually written. `completed`, `finished_at`, per-section `SectionDone`, `entries` (sha256 and size of each database dump and system file: `db/...`, `panel/...`, `system/...`, checked by the import before it uses them) and `warnings`.

`SectionDone.skipped` counts sockets, fifos, devices, unreadable files and other filesystems. `SectionDone.changed` counts files that changed while they were copied (the copy holds the size they had when opened).

### `EntryHash`

`bytes` and `sha256` of one entry.

### `Sidecar`

`<stem>.json` next to a snapshot: what the list shows without opening the file (the passphrase is not kept anywhere). `origin` is `local` (made here) or `pulled` (fetched from another server).

### `host_slug`

The host part of a file name: lowercase letters, digits and dashes; any run of other characters becomes one dash; trimmed of dashes; at most 40 characters (trailing dashes removed again after the cut); `server` when nothing is left.

### `stem_for`, `file_name`

`stem_for` is `<host_slug>-YYYYMMDD-HHMMSSZ` (UTC). `file_name` appends `EXTENSION`.

### `is_valid_stem`

`^[a-z0-9][a-z0-9-]{0,40}-\d{8}-\d{6}Z$`. A caller never names a path: only a stem of this shape, joined to `SNAPSHOT_DIR` (or `INCOMING_DIR`). Implementation: ASCII only, strip the `Z`, the last 15 characters are `YYYYMMDD-HHMMSS`, the part before is the host plus a dash; the host is 1 to 41 bytes, starts with a lowercase letter or digit, and holds only lowercase letters, digits and dashes.

### `stem_of`

The stem of a snapshot file name, or None for anything else (wrong extension or an invalid stem).

### `check_passphrase`

At least 12 characters with three kinds of characters (lowercase, uppercase, digits, others), or at least 20 of any kind. The file holds every secret of the server and can be copied anywhere; the passphrase is all that protects it.

### `encrypt_writer`

Encrypts everything written to it for `passphrase` with an age scrypt recipient at work factor `log_n`. `finish()` on the returned writer writes the last chunk, which is what lets a reader tell a complete file from a cut one.

### `OpenError`

Why a snapshot could not be opened, in words for the operator (`Display`):
- `Passphrase`: the passphrase does not open it.
- `NotASnapshot(why)`: not an age file, or one not made for a passphrase.
- `TooExpensive`: it asks for more scrypt work than `MAX_LOG_N` allows ("it was not made by the panel").
- `Io`.

### `decrypt_reader`

A file too short or too odd to hold an age header comes back as an I/O error (`UnexpectedEof` or `InvalidData`) from the header parser; that is mapped to `NotASnapshot("it does not start like an encrypted snapshot")`. A non-scrypt age file is `NotASnapshot("it is not encrypted with a passphrase")`. The identity's max work factor is `MAX_LOG_N`. `DecryptionFailed` and `NoMatchingKeys` map to `Passphrase`, `ExcessiveWork` to `TooExpensive`.

### `HashWriter`

Counts and hashes the bytes on their way to the file: the sha256 of the whole snapshot without reading it back. `counter` is the same count in an `Arc<AtomicU64>`, readable from outside the layers stacked on top (age's writer does not hand out what it wraps). Hashes only the bytes the inner writer accepted.

### `hash_file`, `sha256_hex`

`hash_file`: sha256 and size of a file, streamed in 256 KiB reads. `sha256_hex`: hex sha256 of a buffer.

### Tests

- `stems_round_trip_and_reject_paths`: `Panel.Example.com` at 2026-11-27 13:05:09 UTC gives `panel-example-com-20261127-130509Z`, valid, and `stem_of(file_name(stem))` round-trips. Refused: empty, `../etc-...`, uppercase, leading dash, missing `Z`, a 7-digit date, underscore, slash. A `.tar` name has no stem. `...` slugs to `server`; 80 `a`s slug to 40.
- `passphrase_rules`: `short1A!` and `alllowercaseletters` refused; `Lowercase12345` and `twenty characters long` accepted.
- `age_round_trip_and_wrong_passphrase`: round trip at work factor 10; a wrong passphrase is `Passphrase`; `not age` is `NotASnapshot`.
- `manifest_reads_unknown_and_missing_fields`: unknown fields are ignored and missing ones default.

## `agent/src/snapshot/http_range.rs`

Serving a snapshot file with HTTP ranges, so a download (or a pull by another server) that breaks off resumes where it stopped instead of starting over at byte 0 of many gigabytes. One range per request (`bytes=a-b`, `bytes=a-`, `bytes=-n`); anything else is answered with the whole file, as RFC 9110 allows.

### `Wanted`

`Whole`; `Part(first, last)` with first and last byte inclusive; `Unsatisfiable`, answered 416 because the range starts past the end.

### `wanted`

What to send for `range` (the Range header) of a file of `len` bytes. `if_range` must name this file's ETag, or the whole file is sent: the bytes the client holds belong to another version. Rules: no Range, a unit other than `bytes=`, several ranges (a comma), an empty file, an unparseable or reversed range all mean `Whole`. `bytes=-n` is the last n bytes (`-0` is unsatisfiable; n larger than the file gives the whole file as a part). An end past the file is clamped to the last byte. A start at or past `len` is unsatisfiable.

### `serve`

The response for `path`: 200, 206 or 416, with the body left out for HEAD. `etag` is the strong ETag (the file's sha256 in quotes). Every response carries `Accept-Ranges: bytes`, the ETag, `Cache-Control: private, no-store, no-transform` and `X-Content-Type-Options: nosniff`. 416 carries `Content-Range: bytes */<len>`. 200/206 carry `Content-Type: application/octet-stream`, `Content-Length`, `Content-Disposition: attachment; filename="<download_name>"`, and 206 adds `Content-Range: bytes a-b/len`. The body streams in 256 KiB reads from the seeked file, limited to the count. A missing file is `NotFound`.

### Tests

- `ranges`: each rule above, including `bytes=90-500` clamped, `bytes=-500` on 100 bytes as `Part(0, 99)`, multi-range, reversed range, another unit and a non-numeric start all `Whole`.
- `if_range_must_match_this_version`: a matching If-Range gives the part, another ETag gives the whole file.

## `agent/src/snapshot/import.rs`

Importing a server snapshot on a freshly installed panel: this server takes over everything the old one hosted.

The files go back where they were (site configs, app units, certificates and app env files hold no IP address, so the same paths work here), the databases are loaded, the DNS zones move to this server's addresses, and then nginx, the apps, mail and the rest are started. Each step is written to a journal, so a failed import is resumed where it stopped, or discarded. A snapshot is trusted like a backup: importing one gives it the server (it brings root's SSH keys, units and cron jobs), so only import snapshots you made.

### `IMPORT_DIR`

`/var/lib/vps-panel-import`: root-only staging (mode `0700`, owned 0:0), outside the panel's own folder; on the same filesystem as `/srv` and `/var` on a usual VPS, so files are renamed into place rather than copied. Each import stages in `<IMPORT_DIR>/<stem>` (`staging`), with its journal at `<stem>/journal.json` (`journal_path`, mode `0600`).

### `PreflightReq`, `ImportReq`

Both carry the snapshot `name` (its stem) and the `passphrase`. `ImportReq.replaces_old` (default false): this server replaces the old one for good, so it takes the old server's My Networks identity and networks too.

### `Check`, `Preflight`

`Check` is one preflight line: an `id`, a `level` of `"ok"`, `"warn"` or `"block"`, and a message. `Preflight` returns the manifest, the checks, `can_import` (no `block`), `resumable` (an earlier import of this snapshot stopped part way: importing again continues it) and the steps already done.

### `Journal`

The import's state, saved after every step:

- `snapshot`, `started_at`, `done` (step names), `finished`, `notes`.
- `created_dbs`, `created_pg_dbs`, `created_users`: what this import created. `restored_pg_dbs`: the PostgreSQL databases that are complete.
- `owners`: how far the staged files have this server's owners (`old`, `marked`, `set`).
- `placed`: paths this import put in place (for Discard).
- `uid_names` / `gid_names`: uid / gid -> name on the old server (from the archive's headers).
- `zone_ids`, `zones`: the pdns zone ids and names taken over, for the DNS moves.
- `merged_schemas`: the schemas (`pdns`, `mail`) whose rows are merged into this server's: a resumed dns-mail step does not merge them again.
- `emptied`: folders (Docker volumes, Redis) emptied for the snapshot's copy: a resumed step does not empty them again, which would delete what the first attempt had already moved in.
- `replaced`: what this server had where the snapshot put its own files: moved aside under the staging's `replaced/`; Discard puts them back.
- `mail_domain_ids`: mail domains (`virtual_domains` ids) this import created, for Discard.
- `own_zone`: this panel's own zone as it was, when the snapshot's copy of it took its place (`make_way_for_own_zone`), for Discard.
- `own_host_kept`: the panel hostname's records are back in the snapshot's copy of the own zone (`keep_own_host_records`): a resume does not do it again.
- `new_db_accounts`: the MariaDB accounts of `users.sql` this server did not have before it ran, as written there. `None` until the mariadb step gets to `users.sql`; Discard drops these and no other.
- `discarding`: a Discard of this import stopped part way: only Discard again goes on from here; an import would redo what it already undid.

### `SavedZone`, `ZoneRecord`, `ZoneKey`

`SavedZone` is one PowerDNS zone as it was: enough to make it again.

- `id`: its `domains.id` here: a zone of that name with another id is the snapshot's copy, which an earlier attempt took.
- `name`; `kind`: `domains.type` (`NATIVE`, `MASTER`, ...).
- `host`: the panel hostname that lives in it: its A/AAAA stay this server's.
- `records`: its `pdns.records` rows (`ZoneRecord`: name, type, content, ttl, prio, disabled, auth; read as `ZoneRecordRow`).
- `meta`: `domainmetadata` kind and content pairs.
- `keys`: its DNSSEC keys (`ZoneKey`, one `pdns.cryptokeys` row: flags, active, published, content; read as `CryptoKeyRow`): without them a signed zone comes back unsigned while the parent zone still has its DS record.

### `load_journal`, `unfinished`, `save_journal`

`unfinished` is true when an import of this snapshot stopped part way: it can be continued or discarded.

### `locate`

The snapshot file, made here (`SNAPSHOT_DIR`) or pulled (`INCOMING_DIR`). Only a valid stem is accepted (`format::is_valid_stem`), and only a regular file (not a link) is taken.

### `open_error`, `read_manifest`

`open_error` maps `OpenError::Io` to `AgentError::Io` and the rest to `Invalid` with the operator message. `read_manifest` runs `archive::read_manifest` in `spawn_blocking`.

### `preflight`

Reads the manifest (so a wrong passphrase fails here), looks for an unfinished journal, and runs `checks`. A journal with `discarding` set adds the block check built by `discard_stopped` (id `discard`): "A Discard of this import could not put everything back and stopped: discard it again." `import::start` answers the same sentence as a conflict.

### `checks`

- `format`: block when the snapshot's format is newer than `format::FORMAT`.
- `version`: warn when the manifest names no commit; ok when this panel knows the commit (`pull::knows_commit`: same version or newer); block otherwise ("Update this panel first (the Update button), then import."), showing the first 12 characters of the commit.
- `version-local`: warn when the old panel had local changes (`panel.dirty`): the import may not know all of them.
- `arch`: warn when the manifest names an architecture and it differs from this server's: apps with compiled parts need a redeploy.
- `os`: warn when the manifest names an OS version and it differs from this server's.
- `empty`: ok when resuming; otherwise block unless `occupied` finds nothing: the import replaces what a server hosts, so it only runs on a freshly installed panel.
- `disk`: needs the sections' estimated bytes + 2 x the snapshot file size + 2 GiB free on `/var/lib`; block when less, warn when free space cannot be read.
- `docker`: ok note that Docker is installed if needed and its containers and volumes are brought back.
- `tailscale`: warn: this server has to log in to Tailscale once (Apps > Tailscale).
- `services`: warn listing `foreign_services`: set up by hand on the old server (not by the panel or a package), so their program, settings and data have to be moved by hand.

### `occupied`

What makes this panel not fresh: anything an import would collide with. Apps, sites and redirects in panel.db; any non-hidden entry in `/srv/apps`; mail domains; MariaDB databases that are neither reserved nor `vpsnap_*` scratch schemas; and DNS zones other than the zone of this panel's own name (the setup wizard can make it), i.e. a zone equal to the panel host or one the panel host ends in as `.<zone>` (both lowercased). The occupancy reasons are listed as `N app(s)`, `N site(s)`, `N redirect(s)`, `files in /srv/apps`, `N mail domain(s)`, `database(s) ...` and `DNS zone(s) ...`.

### `start`

Refuses overlap (`export::refuse_overlap`), locates and opens the snapshot, refuses while a Discard stopped part way, reruns `checks` and refuses with every block message joined. Makes `IMPORT_DIR` (`0700`, root) and the staging folder, creates task `snapshots.import`, and continues the unfinished journal or starts a new one.

- On success it logs that the panel restarts in a few seconds and asks for the old server's login, finishes the task, then schedules `systemd-run --on-active=5 --collect --unit=vps-panel-after-import systemctl restart vps-panel-agent vps-panel`: every startup check (privacy, mail routing, webmail) runs against what was imported, and this task has ended by then.
- On failure it saves the journal and logs: import the snapshot again to continue from here, or discard what was imported.

### `STEPS`, `run`

The steps, in order: `unpack`, `packages`, `accounts`, `files`, `panel-a`, `mariadb`, `dns-mail`, `postgres`, `docker`, `services`, `settings`, `panel-b`. A step listed in `done` is skipped ("done earlier"); each finished step is appended to `done` and the journal saved.

- `panel-a`: first a copy of this panel's records as they were, for Discard (`panel-before.db` in the staging, via `VACUUM INTO`). Taken once: a resumed step must not copy what part A already wrote. Then `merge::merge_panel_part_a` with the staged `panel/panel.db`.
- When all steps are done: `finished`, the journal saved, `summary` logged, and the staging folder removed: it held a decrypted copy of everything. The journal goes with it.

### `summary`

The "still to do by hand" list logged at the end:

1. Point DNS at this server: at the registrar, the name servers' glue records and records hosted elsewhere get this server's addresses.
2. Reverse DNS (PTR) for this server's IPs, at its provider, to the panel's host name (mail delivery needs it).
3. When DNS points here, take over the old panel host name under Settings > Panel hostname.
4. Mail and app data written on the old server after the snapshot is not here: stop the old server's apps and mail first, or make a new snapshot.
5. SSH host keys are this server's own: clients that knew the old server warn once (`ssh-keygen -R <name>`).
6. Delete the snapshot file on both servers: it holds every password and key.
7. Only when there are any: the services set up by hand that were not moved.

Then every journal note.

### `step_unpack`

A half unpack from an earlier attempt starts over: `fs`, `db`, `panel` and `system` in the staging are removed first. `unpack` runs in `spawn_blocking`; its uid/gid names go into the journal. Then `normalize_implicit_dirs` over the manifest's section roots (logged when it fixed any) and at most 20 of the snapshot's warnings are logged.

### `manifest_roots`

The paths the snapshot's sections start at, from the staged manifest.

### `normalize_implicit_dirs`

The folders above each section root (`/etc` above `/etc/nginx`, `/var/lib` above `/var/lib/rspamd/dkim`) have no entry in the archive: the unpack made them with the agent's umask (`0770`, root's). They become `0755` root:root, what such a folder is on a fresh server, in case one is created here. Folders inside a root keep the mode they had. It stops at `/` or at an ancestor that is itself inside a root. Returns how many were set.

### `unpack`

Unpacks into the staging with permissions and ownership preserved, xattrs not unpacked, overwrite on.

- The first entry must be `manifest.json` ("not a server snapshot (no manifest first)").
- `index.json` is parsed, not written.
- For `fs/` entries the header's uid -> user name and gid -> group name are collected (first one wins).
- `unpack_in` refuses `..` and absolute paths: nothing lands outside the staging folder; a refused entry fails the import ("the snapshot holds a path outside its folders").
- A missing or not `completed` index fails: "the snapshot is incomplete (no index at its end): the export did not finish".
- Every entry listed in the index is hashed and compared (`<entry> does not match its checksum: the snapshot is damaged`).
- Returns the names and the index warnings.

### `read_json`, `has_cmd`, `container_exists`

`read_json` returns `Value::Null` for a missing or unreadable file. `has_cmd` is `command -v`. `container_exists` is `docker inspect --type=container`.

### `CONTAINER_RECIPES`

The old server's quick-install containers (the original comment called them "A's", A being the server the snapshot was made on), named like their recipe: `qdrant`, `pgadmin`, `phpmyadmin`, `roundcube`, `n8n`. The import checks the old server's container names (`old_containers`) against this list.

### `old_containers`

Container names from `system/docker.json`, leading `/` trimmed.

### `install`

Runs a quick-install recipe (`quick_install::run`) and waits for its task, polling every 3 seconds. A failed install stops the import ("fix it and import again to continue"); a task that disappears is an error too.

### `step_packages`

Installs what the old server had and this one lacks: Docker when the old server had it and there are containers, staged volumes (`fs/var/lib/docker/volumes`) or Docker apps (`*.docker.json` in `fs/etc/vps-panel/apps`); PostgreSQL when `db/postgres` exists and `psql` is missing; Redis when `fs/var/lib/redis` exists and `redis-server` is missing; Tailscale when it was installed; each `CONTAINER_RECIPES` container the old server had and this one lacks.

### `step_accounts`

Accounts made on the old server's /users page, with their passwords. A name that is not `system::is_safe_unix_name` or is in `RESERVED_SYSTEM_USERS` is not made (journal note). An existing account is left. Home: the recorded one when under `/home/`, else `/home/<name>`; shell: the recorded one when in `ALLOWED_SHELLS`, else `/bin/bash`. `useradd -M -d <home> -s <shell> <name>` (no home is created: it arrives in the `homes` section), recorded in `created_users`; then `usermod -p <hash>` when the shadow hash is non-empty and has no `:` or newline; then `usermod -aG` for each recorded group that exists here (not the user's own group).

### `Place`

Where each part of `fs/` goes, and how: `Put` (into place; the snapshot's copy wins over one already here) or `Skip` (kept only for reference; this server's own configuration stays).

### `placement`

What the import does with `fs/<path>`; checked from the most specific rule down.

- `Skip` (this server's own configuration stays; the snapshot's copy is only for reference): `/etc/postfix`, `/etc/dovecot`, `/etc/rspamd`, `/etc/powerdns`, `/etc/ufw`, `/etc/ssh`, `/etc/sysctl.d`, `/root/.ssh` (merged separately by `merge_root_ssh`), `/var/lib/docker` and `/var/lib/redis` (moved by the docker step through `fill_from_stage`), the panel's own nginx site `/etc/nginx/sites-available/vps-panel.conf` and `/etc/nginx/sites-enabled/vps-panel.conf`, and `/etc/nginx/vps-panel-access.conf`; each path and everything below it.
- `/etc/fail2ban/jail.d/`: only `zzz-vps-panel-policy.conf` is put (the operator's ban policy); the rest is this install's own.
- `/etc/vps-panel/certs/<own panel host>` is skipped (the hostname as it is now): this panel keeps its own certificate for its own name.
- `/etc/vps-panel/installed-commit`, `installed-commit.pending`, `failed-update`, `firewall-set` and `panel-vhost.saved` are skipped: they describe this server's own installation and updates.
- Everything else is `Put`.

### `place_tree`

Moves `from` (a staged tree) onto `to`, merging folders, after checking `placement`. `record` hears of every move before it is made (`note_move`) and saves the journal, so an import that is stopped at any point goes on without taking its own files for this server's, and Discard knows every path. `aside`: where something this server has at a path goes when the snapshot's copy replaces it (recorded in `replaced`), so Discard can put it back; `None` removes it.

- Nothing at `to`: the parent folders are made and the staged tree is moved in whole; `to` goes into `placed`.
- A folder on both sides (and `to` not a link): recursion into the children. A folder this server has already keeps its own mode and owner. Copying the staged folder's onto it once turned `/etc`, `/var` and `/root` into `0770` root:root (the archive has no entry for a section's parent folders; the unpack made them with the agent's umask): no other user could read `/etc/passwd`, and MariaDB's socket logins, nginx's workers and the rest stopped working.
- A file (or a folder of another kind) here already: the snapshot's copy replaces it. It is moved aside to `<aside>/<path>` and recorded in `replaced`, because Discard used to delete the snapshot's copy and so left the server without the file it had (a fresh install's cron file, a MariaDB drop-in). Without `aside` it is removed.

### `fill_from_stage`

Replaces `live`'s content with the staged copy at `staged` (a Docker volume's data, Redis's folder). `live` is emptied once, and that is in the journal (`emptied`, under `key`) before anything moves; then every staged entry is moved in and the staged folder removed. A resumed import so moves only what is still staged and never empties `live` again: emptying it a second time deleted what the first attempt had already moved in, with no copy left. `keep_owner` gives `live` the staged folder's owner (a volume's: the container's user).

### `empty_dir`

Removes everything inside `dir`, not `dir` itself.

### `move_children`

Moves every entry of `staged` into `live` (made if missing; with `keep_owner` it takes the staged folder's uid/gid), then removes `staged`. An entry an interrupted move left half done in `live` is replaced by the staged one. Returns how many entries moved.

### `move_path`

`rename(2)`. When the staging is on another filesystem (`EXDEV`), `copy_then_rename`: `cp -a` to a hidden name beside the target (`.vps-panel-moving-`), then a rename, so the target is either absent or complete; the source is renamed (`.vps-panel-moved-`) before it is removed, and entries with that name are never placed. Undoing a placed path also removes such a half copied neighbour (`remove_unfinished_move`; transfers use it too).

### `owner_maps`

The old server's uid / gid -> this server's, by name (from the journal's `uid_names` / `gid_names`). Numbers that mean the same here are left out. A name unknown here maps to 0 (root) and is listed in the returned unknowns.

### `change_owners`, `set_staged_owners`

Gives every staged file that will be placed this server's owner of the same name (`lchown`, so links themselves are changed, not their targets). In two passes, because the old and new numbers overlap: the first writes the new number plus a mark (`mark_owner`), the second takes the mark off (`unmark_owner`). Which pass is done is in the journal, so a stopped import does not map a file twice. Returns how many paths changed.

### `step_files`

- First `leave_out_refused_units`: a `vps-app-*.service` whose `ExecStart=` does not pass `validate::clean_exec_start` is taken out of the staging, with a note to deploy that app again (test `an_app_service_with_a_refused_start_command_is_left_out`).
- Places every top-level entry of the staged `fs/` at `/<entry>` with `place_tree`, with `<staging>/replaced` as the aside folder and the current panel host (lowercased) as the own host.
- Owners first, while the files are still staged (`set_staged_owners`): `owner_maps` then `change_owners` over everything that will be placed; unknown owners give the journal note "owners unknown on this server, given to root: ...".
- Then `merge_root_ssh`.

### `merge_root_ssh`

root's SSH: the old server's keys are ADDED (never replacing the key that reaches this server), its deploy keys and Host aliases come over. `/root/.ssh` is made `0700` if missing.

- `authorized_keys`, `known_hosts`: each non-empty line not already present is appended.
- `config`: whole `Host` blocks the config does not have yet are appended (a block counts as present when its first line appears in the current config).
- Changed files are written `0600` and logged as `/root/.ssh/<name>: N added`.
- Any other file (a deploy key, ...) is copied in, as `<name>.from-snapshot` when a file of that name exists here, then set `0600` and owned by root.

### `host_blocks`

The `Host ...` blocks of an ssh config, each with its lines (lines before the first `Host` are dropped; the match is case-insensitive).

### `mariadb_file`

Loads a SQL file into MariaDB with `mariadb --local-infile=0` (`LOAD DATA LOCAL` is off, so a dump cannot read files from this server), optionally into one database; a `.zst` file is piped through `zstd -dc` under `pipefail`. Paths and names go in as positional arguments.

### `step_mariadb`

- Databases first (the grants name them), accounts after. `created_dbs` is set from the manifest's database list and saved before loading. Every `*.sql.zst` that is not `*.data.sql.zst` is loaded, in name order.
- `users.sql` leaves an account this server has alone (`CREATE USER IF NOT EXISTS`), so Discard may drop only the ones it makes. Which those are is taken once, before it runs (`new_db_accounts` = `new_accounts(created_accounts(sql), accounts here)`): a resume finds the first attempt's accounts here already.

### `step_dns_mail`

For each of `pdns` (scratch schema `vpsnap_pdns`, schema SQL `dns::PDNS_SCHEMA`, parent `domains`, children `records`, `domainmetadata`, `cryptokeys`, `comments`) and `mail` (scratch `vpsnap_mail`, `mail::MAIL_SCHEMA`, parent `virtual_domains`, children `virtual_users`, `virtual_aliases`), skipped when the snapshot has no `<schema>.data.sql.zst`:

- Merged by an earlier attempt of this step (`merged_schemas`): merging again would find every name here already and take nothing, so it is skipped. The scratch schema is still dropped, since the attempt that merged it may have stopped before its scratch copy went. For `pdns`, `keep_own_host` runs: a resume whose first attempt merged pdns but stopped before this server's hostname records went back puts them back now, before the mail part can stop the step again (a no-op once done).
- Otherwise: the scratch schema is dropped and created, this panel's own schema SQL is loaded into it (`exec::run_with_input`), then the snapshot's rows (`mariadb_file` into the scratch). For `pdns`, `make_way_for_own_zone` runs before the merge (its note is logged). Then `merge::merge_schema` by `name`.
- What the merge took goes in the journal before anything else can fail: a resume then does not merge again (which would take nothing and lose these ids), and the ids are what the IP moves and Discard work on. For `pdns` the new ids and names are recorded with `record_zone` (the merge's `ids`, ordered by old id, and `taken` are in the same order); for `mail` the new ids go into `mail_domain_ids`.
- Names skipped because this server has them are noted (`<schema>: kept this server's own ...`), except, for pdns, zones this import took earlier: those are not "this server's own".
- The schema is recorded in `merged_schemas` and the journal saved. For `pdns`, `keep_own_host` runs right away, not after the mail part: if that fails, the panel hostname must not go on resolving to the old server, which would keep the operator from the panel that resumes or discards.
- The scratch schema is dropped; `<schema>: N taken[, M here already: ...]` is logged.

After both schemas:

- `keep_own_host` once more, for a resume whose pdns merge an earlier attempt recorded but which stopped before the hostname's records were back (a no-op once done).
- The zones move to this server's addresses. IPv4: with this server's IPv4 known (`dns::own_addrs`) and zones taken, `merge::move_zones_ipv4` from the manifest's old IPv4; unknown IPv4 gives the note that the DNS records still name the old server's.
- IPv6, when the old server had one: the old v6 (and old v4) are added to the "own" address sets, and every taken zone whose IPv6 is on (`dns::zone_ipv6_on`) is collected. With an IPv6 here, `dns::move_zones_ipv6` moves them. Without one, and only when some taken zone had IPv6 on: IPv6 is switched off in those zones (`dns::set_zone_ipv6(.., false, ..)`), `merge::unpin_ipv6_mail` sends IPv6-pinned mail domains over IPv4 (every pinned row of `mail.virtual_domains`, not only the imported ones), and a note names the zones, says Domains > a domain > IPv6 switches it back on once there is an address, and how many mail domains now send over IPv4.
- DNSSEC zones are signed again for their moved records: `pdnsutil rectify-zone` per taken zone.
- PowerDNS learns of zones written straight into its database only when its zone list refreshes (every 5 minutes): until then it answered REFUSED for them, and its packet cache kept that answer. So `pdns_control rediscover` first, then `pdns_control purge` to empty the cache.

### `make_way_for_own_zone`

This panel's own zone (the one its hostname is in: the occupancy check lets a fresh panel have it), when the snapshot has a zone of that name too. The merge skips a name that is here already, so the old server's records for the domain (its sites, MX, DKIM, SPF) used to be dropped and only a note said so. Now the zone as it is goes in the journal (`own_zone`, a `SavedZone` with records, metadata and DNSSEC keys; Discard makes it again) and out of PowerDNS (its `records`, `domainmetadata`, `cryptokeys`, `comments` rows and the `domains` row, in one transaction), so the merge takes the snapshot's; the records for this panel's hostname are put back after it (`keep_own_host_records`).

- A zone saved by an earlier attempt is reused: only its removal may be left to do.
- Nothing happens when the panel host is empty, no zone here contains it (the panel host equals the zone or ends in `.<zone>`, lowercased), or the scratch schema has no zone of that name. When a saved zone is reused and no zone of its name is here any more, nothing happens either.
- A newly saved zone goes into the journal (`own_zone`, journal saved) before anything is removed.
- A zone of that name that is not the saved one (`is_servers_own_zone` is false) is the snapshot's copy, which an earlier attempt of this step took: it stays.
- Returns the note `pdns: the snapshot's <zone> takes the place of this server's own; the records for <host> stay this server's`.

### `keep_own_host`

The panel hostname keeps this server's addresses in the snapshot's copy of its zone. Only once the pdns merge is in the journal (`merged_schemas` has `pdns`), and only once (`own_host_kept`): a call that finds it done (or the merge not yet recorded) does nothing; it also does nothing without a saved own zone. It looks up the zone of the saved zone's name. Only when one exists and it is the snapshot's copy (`is_servers_own_zone` false): if its id is not yet in `zone_ids` (taken by an attempt that stopped before its ids were saved) it is recorded first (`record_zone`, journal saved), then `keep_own_host_records` puts the records into it. Either way `own_host_kept = true` and the journal is saved.

### `keep_own_host_records`

Puts the A/AAAA records of this panel's hostname, as they were in its own zone, into the snapshot's copy of that zone (`zone_id`), in place of what the snapshot has for that name: for each of A and AAAA that the saved records have, the snapshot's rows of that name and type are deleted, then the saved rows inserted (`disabled` default 0, `auth` default 1). Nothing is done when the saved zone has no A or AAAA record for the host. One transaction that removes what it adds: running it again (a resume after it failed) leaves the same records.

### `own_host_records`

The A/AAAA records of the panel hostname in a saved zone (name compared case-insensitively).

### `is_servers_own_zone`

Whether the zone `found` (of the saved zone's name) is this server's own one rather than the snapshot's copy of it: `found == saved.id`. A journal from before ids were saved (`saved.id == 0`) tells them apart by the ids this import took (own when not among them).

### `record_zone`

Records a zone the import took in the journal. A zone of that name there already gets the new id: the old one names a zone that is gone.

### `restore_zone`

Puts a saved zone back as it was (Discard), with its records (`disabled` default 0, `auth` default 1), metadata and DNSSEC keys (`published` default 1), under a new `domains` row of the saved name and kind. A zone of that name that is not the saved one is the snapshot's copy, which the removal of the import's zones missed: it goes first. When a zone of that name exists and is the saved one, or the journal is from before ids were saved (`id` 0, it cannot tell), it is left. One transaction.

### `created_accounts`

The MariaDB accounts `users.sql` makes (`CREATE USER IF NOT EXISTS <account>`), as (account as written, user name, host). Only accounts written the way the export writes them: a quoted name and host (backticks, single or double quotes, matching at both ends), nothing else; a name or host containing a quote, `;` or `\` is not taken. The account text ends before ` IDENTIFIED` or a trailing `;`.

### `new_accounts`

Of the accounts `users.sql` makes, the ones not among `here` (User, Host of `mysql.user`) and not a service account (`databases::is_reserved_user`): the ones the import creates. A host differing only in case counts as here, so such an account is kept on Discard.

### `step_postgres`

Skipped without `db/postgres`. Starts `postgresql`. Loads `roles.sql` with `runuser -u postgres -- psql -X -q`: errors such as an existing role are expected and psql goes on.
Installs pgvector first when a dump needs it. A database this server already has under one of the names stops the import with a sentence. Each database is recorded before it is restored and again once complete; a resumed import drops and restores only the ones that are not. Each `*.dump` is restored with `runuser -u postgres -- pg_restore --create --exit-on-error -d postgres`, fed from stdin: the staging is root's (`0700`), and the restore runs as postgres, which could not open the file itself. A failed restore fails the step, and the import can be run again.

### `step_docker`

- Volumes: only when Docker is here and the snapshot has volumes (`fs/var/lib/docker/volumes`). The panel's quick-install containers (`CONTAINER_RECIPES`) the old server had are stopped first and started again after.
- Each volume's labels are read from `system/docker.json` and passed to `docker volume create --label k=v ... <name>`; its mountpoint comes from `docker volume inspect -f {{.Mountpoint}}`. Then `fill_from_stage(<name>/_data, mountpoint, "docker-volume:<name>", keep_owner = true)`: numeric owners stay, because they are the container's users (no name remapping as in the files step). The key `docker-volume:<name>` goes into `placed`.
- A volume whose staged `_data` is gone or whose key is in `placed` was filled by an earlier attempt of this step (its staged copy is gone by then) and is skipped.
- When quick-install containers were brought back, a note asks to check their settings under Apps > Quick install (host names, URLs).
- Redis (whether or not Docker is here): its data folder is left out of the files step and filled here with the server stopped. The original comment put it as "`placement` skips it while `redis-server` runs": in the code `placement` skips `/var/lib/redis` unconditionally, so the folder is never moved in under a running Redis. Only when the staged `fs/var/lib/redis` exists, `redis:/var/lib/redis` is not in `placed` yet and `redis-server` is installed: `systemctl stop redis-server`, `fill_from_stage` into `/var/lib/redis` under key `redis:/var/lib/redis` (no owner kept), `chown -R redis:redis /var/lib/redis`, `systemctl start redis-server`; the fill's error is raised only after Redis is started again. The key goes into `placed`.
- Docker apps (an app in panel.db's `apps` with `/etc/vps-panel/apps/<name>.docker.json`; also whether or not volumes were filled): their image is pulled or built again from the restored settings and source, by `docker_apps::run_deploy` with a `CreateApp` of `name`, `source_dir`, `port`, `subdomain`, `issue_ssl: false`, `skip_dns_check: true`, `step: "all"`, `runtime: "docker"`. A failure is a note ("deploy it again from Apps"). An app that was stopped on the old server (`stopped_apps`) is not deployed, with a note.

### `step_services`

- `systemctl daemon-reload`.
- A site whose config nginx refuses is set aside, not the import: up to 50 rounds of `nginx -t`; the file named in an error of the form `... in /etc/nginx/sites-enabled/<file>:...` is removed from `sites-enabled` (its file stays in `sites-available`) and listed in a note. The panel's own `vps-panel.conf` is never removed; an error naming it, or one that names no site, ends the loop with the note `nginx refuses its configuration: <last line>`. Then `systemctl reload nginx`.
- Every app that is not a Docker app: `systemctl enable --now vps-app-<name>`; a failure is a note. One that was stopped on the old server stays stopped, with a note.
- `ssl::regenerate_mail_sni` (the mail certificates map; failure is a note), then reload postfix, reload dovecot, restart rspamd, reload fail2ban, reload pdns (errors ignored), then `mail_ip::ensure_at_startup`.

### `ufw_args`

A rule line from `ufw show added` (`ufw allow 8080/tcp comment 'x'`) as arguments, quotes respected (single or double quotes group words and are dropped). None when the line does not start with `ufw ` or has no arguments.

### `step_settings`

- Firewall: the old server's extra allow rules. Each `ufw allow ...` line of the old `ufw show added` that this server does not list is run as `ufw <args>` (`ufw_args`). Its other rules (deny, limit, ...) are listed in a note, because they may shut this server's own access.
- SSH server: port, idle timeout, password and root login from the staged `fs/etc/ssh/sshd_config.d/00-vps-panel.conf` (`Port`, `ChannelTimeout session=<N>m`, `PasswordAuthentication yes|no`, `PermitRootLogin <value>`, keys case-insensitive), applied through the panel's own checks (`ssh::config_set` with `force: false`; they refuse a change nobody could log in after). A refusal is a note pointing at Settings > SSH server. (The file itself is skipped by `placement`, since `/etc/ssh` is this server's own.)
- Swap, when this server has none (`/proc/swaps` has only its header): the size of the old server's first swap (third field, KiB, divided by 1024 for MB) and its swappiness (default 60), through `swap::set`, then `wait_task`. A refusal is a note.
- The MCP token (AI agents), if the old server had one in its `.env`: written with `set_env_key`; a failure is a note. Left alone when the snapshot has named MCP keys, which come with `merge_panel_part_b`.
- Always a note: Settings > Panel access is this server's own, so the old server's allowed addresses must be entered again if they were used.
- Always a note: automatic backups and the copy outside the server are not taken over; turn them on again here if they were used.

### `wait_task`

Waits for a task to succeed or fail, polling every 2 seconds, at most 200 times (about 400 seconds); a missing task ends the wait.

### `set_env_key`

Sets one `KEY=value` line of `/etc/vps-panel/.env`, keeping the rest (appended when absent). A value with a newline is refused. Written with mode `0640`, owned root and the panel's group (`vps_panel_gid`).

### `step_panel_b`

`merge::merge_panel_part_b`. With `replaces_old` and a staged `panel/node-identity.key`, the key is copied next to panel.db (`node-identity.key`, `0600`, owned by the panel user and group when the uid is known) and the log says this server takes the old server's place in My Networks (shut the old one down). Logs that everyone signs in again.

### `DiscardReq`, `discard`

Undoes what an unfinished import did, from its journal: its databases, accounts and placed files go, and its staging. Packages it installed stay. Reinstalling the server is the sure way back.

The staging holds the only copies of what the import replaced (this panel's own zone, the files moved aside, the panel records): when one of them cannot be put back, or something the import added cannot be removed, the staging stays with the journal, which keeps only what is still to do, and Discard says so and can be run again.

- Runs as the task `snapshots.discard`, alone among backup, snapshot, transfer and reset tasks. The request waits 50 seconds for it (`finished_soon`); after that it answers that Discard goes on in the background.
- Refused for an invalid stem. Without a journal it just removes the staging and answers OK. A finished import has nothing to discard (conflict).
- `discarding` is set and saved first: from here on the import cannot be resumed, since it would redo what this undoes.
- The units it put in place stop before their files go: every placed `/etc/systemd/system/<unit>` that is a `.service` or `.timer` directly in that folder gets `systemctl disable --now`.
- MariaDB: each journal list keeps only what could not be removed, for a second Discard to try again; what went is dropped from it. Deleting by id again is safe: InnoDB never hands out an auto-increment id twice, so a kept id cannot name the zone put back below. Created databases are dropped (never a reserved one).
- Only the MariaDB accounts `users.sql` made (`new_db_accounts`) are dropped (`DROP USER IF EXISTS`): one this server had already stays, and the service accounts are never in the list. The list becomes `None` once all went.
- Zones the import took are removed with `delete_zone`; the ones that could not be keep their id and name in the journal.
- Mail domains it made are deleted by id; their mailboxes and forwarders go with them (`ON DELETE CASCADE`).
- When anything is left (`not_removed`), Discard will report "what the import added could not all be removed (...)".
- This panel's own zone, which the snapshot's copy replaced, is put back with `restore_zone`, then `pdnsutil rectify-zone` sets auth and ordername the way PowerDNS needs them to sign the zone with its keys again (a failure there is only a warning); `own_zone` is cleared. If it cannot be put back, Discard will report `this server's own DNS zone <name> is not back`.
- When MariaDB cannot be reached and there is MariaDB work left (`mariadb_left`), Discard will report that the imported databases, accounts, DNS zones and mail domains are still there (and the own zone is not back, when saved).
- `pdns_control rediscover` and `purge` (as at the end of the dns-mail step).
- The panel's records as they were before part A (`panel-before.db`) come back with `merge::restore_panel_part_a`: its apps, sites and domains go, so the panel counts as freshly installed again. Once back the copy is deleted, so a second Discard has nothing to put back there; a failure is reported as "the panel's own apps, sites and domains are not back".
- PostgreSQL databases it created are dropped (`dropdb --if-exists`, never a reserved one); accounts it created are deleted (`userdel`, without their homes). Both lists are cleared whatever the result.
- Placed paths, newest first:
  - `docker-volume:<name>`: `docker volume rm`, best effort and not kept for another try: Discard does not remove the containers the import set up, and a volume one of them uses cannot go. Keeping it would make every Discard fail. A failure is a warning in the agent log.
  - A path that also held something of this server's (in `replaced`) is left to the loop over `replaced` below, which swaps the original back in: removing it here would, on a second Discard, delete the original put back.
  - Only what the import put there, never a top-level system folder: paths with fewer than 3 components (`/`, `/srv`) are not removed.
  - A path that could not be removed and is still there is kept in `placed` for a second Discard, in the order they were placed (a second Discard walks them backwards again); Discard reports "N file(s) the import put in place could not be removed: ...".
- What this server had where the snapshot's files went: each `replaced` path is put back from `<staging>/replaced/<path>` with `put_back`. A path with no kept copy was put back by an earlier Discard and is skipped. One that fails stays in `replaced` and is reported ("N file(s) this server had are not back").
- `systemctl daemon-reload`; nginx is reloaded only when `nginx::test_config` passes.
- With anything reported, the journal is saved and the error is "Discard did not finish: ... The staging with the saved copies is kept: run Discard again once that is fixed." Otherwise the staging (and journal) is removed.

### `delete_zone`

Removes a zone the import took, with its `records`, `domainmetadata`, `cryptokeys` and `comments` rows, in one transaction: a zone is either gone or still whole for a second Discard.

### `not_removed`

What a Discard could not remove from MariaDB (kept in the journal for the next one), for its message; None when all of it went. Parts: `databases a, b`, `MariaDB accounts ...`, `DNS zones ...` (or `N DNS zone(s)` when the names fell out of step with the ids), `N mail domain(s)`, joined with `; `. An empty `Some([])` account list counts as nothing left.

### `put_back`

Puts back what this server had at `path`, kept aside at `kept` when the snapshot's copy took its place. While `kept` is there, whatever is at `path` is the snapshot's copy (or what a stopped copy of the original left), so it goes first; a top-level path such as `/srv` included, as the original takes its place. Parent folders are made, then `move_path`.

### `mariadb_left`

Discard still has MariaDB work to do from this journal: created databases, a non-empty `new_db_accounts`, zone ids, mail domain ids, or a saved own zone.

### Tests

- `placement_keeps_this_servers_own_configuration`: skipped are `/etc/postfix/main.cf`, the SSH drop-in, the panel's nginx site, `/root/.ssh/authorized_keys`, a fail2ban jail other than the policy (`zz-vps-panel.conf`), a Docker volume's data and the certificate of the own panel host; put are an app folder, a site's nginx file, an app unit, another domain's certificate, `zzz-vps-panel-policy.conf`, a mail folder and a DKIM key.
- `ufw_rule_lines`: plain and quoted-comment rules split correctly; a line not starting with `ufw` is None.
- `ssh_host_blocks`: a config with a leading comment yields two blocks, the first starting at `Host github-shop` with its `IdentityFile`.
- `files_are_placed_merged_and_replaced`: a staged file replaces the live one, a live file the snapshot lacks stays, only the replaced file is listed as placed, and a folder that is here already keeps its `0755` mode although the staged parent (made by the unpack) is `0770`.
- `a_staged_folder_replaces_the_live_one_and_a_resume_keeps_what_moved`: first attempt: emptied, then filled; the live folder holds exactly the staged entries and the staged folder is gone, so nothing is left for a resume to move again. Then an interrupted fill (one entry moved, one half copied): the resume (no second emptying) keeps the moved one and replaces the half one.
- `a_replaced_file_is_kept_aside_for_discard`: a fresh install's `vps-panel-backup` cron file is moved under `replaced/` and listed in `replaced`, and the snapshot's copy is live.
- `discard_drops_only_the_accounts_users_sql_made`: backtick and single-quoted accounts are parsed; a line with a statement after the account (`... ; DROP DATABASE mysql;`) is not taken.
- `discard_never_drops_an_account_this_server_had`: `app@localhost` made on the Databases page before the import stays, `app@%` is another account and is new, `root` is a service account and never listed, and `blog@LocalHost` matches `blog@localhost` here (case-insensitive host).
- `only_the_panel_hostnames_addresses_are_kept`: only the A and AAAA records of the panel host (name case-insensitive) are taken, not its TXT or another name's A.
- `a_resume_never_takes_the_snapshots_copy_for_this_servers_zone`: the server's own zone is the saved id; the copy an earlier attempt took has a new one, whether or not its id reached the journal. A journal from before ids were saved goes by the ids taken.
- `a_zone_taken_again_gets_its_new_id`: recording `Example.com` again replaces the id of `example.com` in place.
- `the_saved_zone_keeps_its_keys_and_an_older_journal_still_loads`: the saved zone's id, keys and record `auth` survive a JSON round trip; a journal written before `id`, `keys`, `new_db_accounts`, `own_host_kept` and `discarding` existed still loads with defaults.
- `discard_knows_when_mariadb_still_has_work`: an empty journal and an empty account list mean no work; a saved own zone or a zone id mean work.
- `discard_puts_the_original_back_over_the_snapshots_copy`: this server's `/srv` was a link to a data volume; the snapshot's `/srv` folder took its place (placed and replaced), and `put_back` restores the link and consumes the kept copy. A file whose snapshot copy an earlier Discard already removed is put back too.
- `discard_names_what_it_could_not_remove`: the full message `databases shop; MariaDB accounts `shop`@`localhost`; DNS zones example.com; 1 mail domain(s)`; a journal whose zone names fell out of step still says how many (`1 DNS zone(s)`).
- `redis_is_left_out_of_the_files_step`: `/var/lib/redis` and its files are skipped by `placement`; the docker step puts them back (`fill_from_stage`) with `redis-server` stopped, so `place_tree` must not be what moves them.
- `parent_folders_without_an_entry_become_0755`: `etc`, `etc/systemd`, `var`, `var/lib`, `var/lib/rspamd` become `0755`; the roots `etc/nginx` and `var/lib/rspamd/dkim` keep `0770`, because roots and what is inside them are archive entries and stay untouched.

## `agent/src/snapshot/inventory.rs`

What a server snapshot says about the server it was made on: the facts the plan needs, the manifest's description, and the `system/*.json` files the import reads to rebuild what lives outside files and databases (accounts made on /users, Docker containers, Tailscale, the firewall, swap). Nothing here fails the export: a fact that cannot be read is left empty and noted.

### `Gathered`

`facts`, `platform`, `source`, `panel`, `inventory`, `system_files` (the `system/<name>.json` documents), `pause` (running containers that use a volume in the snapshot: frozen while their volumes are copied) and `notes`.

### `gather`

- `facts.home_dirs`: the homes of the /users accounts, only those exactly `/home/<name>` (three path components).
- Docker volumes: an anonymous volume (`is_anonymous_volume`) is left out with the note `Docker volume <name> has no name and is left out`; the others go into `facts.docker_volumes` with their mountpoint.
- `facts.redis_dir` is `/var/lib/redis` when that folder exists.
- `pause`: running containers that mount one of the kept volumes.
- The inventory adds the system user names, kept volumes, all container names, `tailscale.installed` and `foreign_services`.
- System files: `system/platform.json`, `system/users.json`, `system/docker.json`, `system/tailscale.json`, `system/firewall.json`, `system/settings.json`, all pretty JSON (`null` if serialization fails).

### `stdout`

Runs a command and returns its trimmed stdout, None on failure or empty output.

### `gather_platform`, `platform`

`gather_platform` is this server's platform, for comparing with a snapshot's (the import preflight). `platform` reads `ID` and `VERSION_ID` from `/etc/os-release`, `uname -m`, `mariadb --version`, `psql --version`, `node --version` and `docker version --format {{.Server.Version}}`.

### `panel_info`

The panel's own commit, in full (`system::installed_commit()`, the one the running agent was built from, else `git rev-parse HEAD` in `system::repo_dir()`), and whether its source has local changes (`git status --porcelain --untracked-files=no` prints anything): then the commit alone does not say what wrote the file.

### `source`

Hostname, the current panel host (`server_ip::panel_host_now`), its IPv4 (`server_ip::resolve_ipv4`) and the server's IPv6 (`server_ip::server_ipv6`).

### `SystemUser`

An account made on /users: what `useradd` + `chpasswd -e` need to make it again on another server (its home folder travels in the `homes` section). Fields: name, uid, home, shell, `sudo` (member of group `sudo`), groups, and `password_hash`, the hash from `/etc/shadow`, so the password stays the same (None when empty).

### `system_users`

Accounts with a uid of 1000 or more (and below 65534) that are not the OS's or the panel's own: `NOT_OPERATORS` is `apps`, `vmail`, `vps-panel` (the panel user), `nobody`, `ubuntu`. Groups come from the member lists in `/etc/group`.

### `Volume`, `Container`, `Docker`

`Docker.raw` is `docker inspect` of every container and volume, for the import: `{"installed": true, "containers": [...], "volumes": [...]}`, or `{"installed": false}`.

### `docker`

Docker's own state is recorded, not copied: the import re-creates volumes and containers through Docker. Images are recorded by reference and digest and pulled or built again there. Docker counts as absent when `docker info` gives no server version. Names come from `docker ps -a` and `docker volume ls -q`; the inspect call is skipped (empty array) when there are no names. A container's volumes are its mounts of `Type` `volume`; `running` is `State.Running`; the leading `/` of its name is trimmed.

### `foreign_services`

Services in `/etc/systemd/system` that neither a package nor the panel made (an operator's own daemon, like a node or a bot run from `/usr/local/bin`). The snapshot cannot know their program, settings and data, so the import lists them to be moved by hand. A unit counts when its name passes `is_foreign_unit_name`, it is a regular file (symlinks there are enablement, not units), `systemctl is-enabled --quiet` succeeds, and `dpkg -S <path>` does not claim it. Sorted.

### `is_foreign_unit_name`

A `.service` that does not start with `vps-app-` or `vps-panel`, nor with a prefix made by Ubuntu's own tooling or cloud images rather than an operator: `snap.`, `cloud-`, `dbus-`, `display-manager`, `sshd`, `syslog`, `systemd-`.

### `is_anonymous_volume`

Docker names a volume nobody named with 64 hex digits.

### `tailscale`

Tailscale's settings (`tailscale debug prefs`), never its node state: a copy of that would be a second machine with this one's identity. The new server logs in itself. `{"installed": false}` when `tailscale` is not on the PATH.

### `firewall`

`ufw status verbose` and `ufw show added`, as `ufw_status` and `ufw_added`.

### `settings`

What the import takes from this server's settings: the few `.env` keys that are not per-install secrets (`PORTABLE`: `MCP_TOKEN`, `ADMIN_EMAIL`, `ACME_EMAIL`, `NETWORK_PUBLIC_URL`, `PANEL_HOST`, read from `/etc/vps-panel/.env`), swap (`/proc/swaps` lines without the header, `/proc/sys/vm/swappiness`) the host name, and `stopped_apps`: the apps someone had stopped (`transfer::source::stopped_on_purpose`: not running and not enabled).

### `inventory`

From panel.db: app names, site domains, panel user count. From MariaDB: `pdns.domains` names, `mail.virtual_domains` names, `mail.virtual_users` count. Certificates: entry names in `/etc/vps-panel/certs` and `/etc/letsencrypt/live` (without `README`, deduplicated, sorted). Cron jobs: files in `/etc/cron.d` starting `vps-panel-`.

### Tests

- `hand_made_services_are_told_from_the_panels_and_the_systems`: `uninet-node.service` and `mybot.service` are foreign; `vps-app-shop.service`, `vps-panel-agent.service`, `snap.lxd.daemon.service`, `multi-user.target` and `sshd.service` are not.
- `anonymous_volumes_are_told_apart`: 64 hex digits are anonymous; `n8n_data` and `vps-app-shop-data` are not.

## `agent/src/snapshot/merge.rs`

Folding an imported server's records into this one: panel.db, the PowerDNS and mail rows, and the move of its DNS from the old server's addresses to this server's.

### `KEEP_SETTINGS`

Settings that belong to this machine, not to the server being moved: kept from this panel whatever the snapshot says. `ipv6.address`, `ipv6.migrated`, `panel.setup_complete`, `panel.setup_step`, and `panel.access_allowlist` / `panel.ip_allowlist`: those two are applied by the import itself, only when the importing browser stays allowed (or the operator would lock themselves out). `backups.schedule`, `backups.state` and `backups.copy` too: this server has a repository and a place outside the server of its own. Settings under `networks.%` are also kept in part A (see `NETWORK_TABLES`).

### `NETWORK_TABLES`

My Networks: `networks`, `network_members`, `networks_dissolved`, `network_invites`. They are this server's place in its networks and stay, unless it REPLACES the old server (then the old server's identity and networks come over in part B).

### `table_exists`, `columns`, `quote`

Helpers over `<schema>.sqlite_master` and `PRAGMA <schema>.table_info`; `quote` double-quotes an identifier with `""` escaping.

### `replace_table`

`main.table` becomes `src.table`, column by column where both have the column (an older or newer panel on either side): `DELETE FROM main.t`, then `INSERT ... SELECT` of the shared columns. A table the snapshot lacks (or this panel lacks, or with no shared column) is left as it is and `false` is returned.

### `PART_A_TABLES`, `merge_panel_part_a`

Part A is what the import needs from the panel database before anything that reads it (DNS reads `dns.ns_pair`): the tables `apps`, `domains`, `sites`, `redirects`, `app_folders`, `app_comments`, `backup_jobs` are replaced with the snapshot's, and the settings are taken without this machine's own (every key except `KEEP_SETTINGS` and `networks.%` is deleted, then the snapshot's are inserted with `INSERT OR REPLACE`, under the same exclusions). It signs nobody out. Returns the names of what it replaced.

### `restore_panel_part_a`

Discard: the tables part A replaced, and the settings, back as they were just before it (`before_db`, a copy of panel.db taken then); the settings table is replaced wholesale. Without it a discarded import left its apps, sites and domains in the panel, which then no longer counted as freshly installed: no snapshot could be imported again.

### `AuditRow`

`ts, actor_id, action, target, request_hash, result, message` of one `audit_log` row.

### `merge_panel_part_b`

The rest, at the very end: the panel's users (their passwords and 2FA), terminal history, the audit log with this panel's own entries kept after it, notification channels, and My Networks when this server replaces the old one. Everyone is signed out.

- This panel's audit entries so far (the import's own included) are read first (in id order), then put back after the old server's with `actor_id` NULL: their actor ids were this panel's users, who are gone. They are put back only when `audit_log` was actually replaced (both sides have it).
- `users`, `terminal_history`, `notifications` are replaced.
- Named MCP keys are added to this panel's own (`add_mcp_keys`); returns how many. They keep working with the same access.
- With `replaces_old`, the `NETWORK_TABLES` are replaced and the snapshot's `networks.%` settings are taken (errors ignored).
- `sessions` and `login_attempts` are emptied (each when the table exists here); `panel.setup_complete` is set to `true`.

### `with_attached`

Attaches the snapshot's database as `src`, runs the closure inside `PRAGMA foreign_keys = OFF; BEGIN IMMEDIATE;` (rows go in table by table; the keys are checked once at the end), commits or rolls back, then turns foreign keys back on and detaches.

### `SchemaMerge`

What the merge of one schema did: `ids` (old id -> new id of each parent row taken), `taken` (names taken: zones or mail domains), `skipped` (names this server has already; the snapshot's rows for them are left).

### `mysql_columns`, `ident`

`mysql_columns`: columns of `schema.table`, in ordinal order, from `information_schema.COLUMNS`. `ident`: backtick quoting with doubled backticks.

### `merge_schema`

Copies the parent rows of `scratch` (loaded from the snapshot) into `live` with new ids, skipping names `live` has (case-insensitive), then the child rows of each, pointed at the new ids: `domains` + `records`, `domainmetadata`, `cryptokeys`, `comments` for PowerDNS; `virtual_domains` + users and aliases for mail. One transaction. Only columns both sides have are copied, never `id`; a child table missing on either side is skipped; in child rows `domain_id` is replaced by the new parent id.

### `spf_with_ip4`

An SPF record with `ip4:<old>` (or `ip4:<old>/32`) terms naming one of `old`, given `ip4:<new>` instead (once: if the new term is already there, the old one is just dropped). None when nothing changes or the record is not `v=spf1`. `content` is PowerDNS's TXT content: the text in double quotes; the result is quoted again.

### `bump_soa`

An SOA record with its serial moved past both the old serial and now (`YYYYMMDDHH`), so secondaries and caches take the changed zone: the new serial is `max(old + 1, YYYYMMDD00 + HH)`. None for fewer than three fields, a non-numeric serial, or a result past `u32::MAX`.

### `move_zones_ipv4`

Points the imported zones (`domain_ids`) at `new_v4`: A records holding one of `old_v4`, SPF `ip4:` terms, and a newer SOA serial. One transaction. Returns how many records changed (SOA bumps are not counted). An old address equal to the new one is skipped.

### `unpin_ipv6_mail`

Mail domains pinned to IPv6 on a server that has none here go back to the default (`ip_preference = 'default', ip_forced = 0` where it was `ipv6`), so their mail goes out at all. Returns the affected row count.

### Tests

- `spf_terms_move_to_the_new_address`: replacement keeps other terms in place; an old `/32` term is dropped when the new address is already there; records without the old address, non-SPF TXT, and a different address that only shares a prefix (`203.0.113.100`) are unchanged.
- `soa_serial_moves_forward`: `2026010101` becomes `2026112713` at 2026-11-27 13:05; `2026112799` becomes `2026112800` (old + 1 wins); garbage gives None.
- `panel_db_merge_takes_the_server_and_keeps_this_machine`: the old server's `apps` table has a column this panel does not (`future`) and the merge still works. After part A: the app arrives, `dns.ns_pair` and `panel.theme` come over, this machine's `ipv6.address` and `networks.node_name` stay, and part A signs nobody out (the session survives). After part B without replacing: the old server's user is the only user, sessions are gone (everyone signs in again), the audit log is the old entry (actor 7) then this panel's import entry with actor NULL, this panel's `tasks` stay, and the old networks do not come over. Part B with `replaces_old` brings the network and `networks.node_name` = `old`.

## `agent/src/snapshot/mod.rs`

Server snapshots: one encrypted file holding everything this server hosts, which a freshly installed panel on another server imports.

- `format`: names, manifest / index types, the age layer.
- `plan`: what a snapshot holds (a fixed list), and the walk over it.
- `archive`: the streaming writer and reader (tar -> zstd -> age).
- `dumps`, `inventory`: databases and facts about the server, gathered before the archive is written.
- `export`: the export task, the size estimate, the startup clean-up.
- `http_range`: serving the file with resumable ranges.
- `import`, `merge`, `pull` (not listed in the original module comment): the import on the new server, the folding of records into its databases, and the transfer from the old server's one-time link.

`#![allow(dead_code)]` covers the module: parts of the format are only read by the import, and rustc 1.95 panics while reporting dead code in this module (an ICE in `check_mod_deathness`).

## `agent/src/snapshot/plan.rs`

What a server snapshot holds, as a fixed list of sections, and the walk over them that both the size estimate and the archive use.

The list is code, not input: no request can add a path. The import decides separately what it puts back where; anything here that holds a per-install secret or this machine's identity is either left out (`.env`, the agent token, the restic key, SSH host keys, Tailscale's node state) or carried only for reference (the Postfix / Dovecot / PowerDNS configuration).

### `ChildFilter`

Which direct children of a root are taken: `All`; `Only(names)` (children with one of these names); `Except(names)` (every child but these); `Prefix(prefixes)` (children whose name starts with one of these); `Contains(part)` (children whose name contains this). It applies only at the first level below the root.

### `Root`, `Section`

A root is a path plus its child filter; a section has an `id`, a `title` and its roots.

### `Facts`

What is true of this server, gathered before planning (so planning itself touches nothing and can be tested): `home_dirs` (home folders of the accounts made on the /users page), `docker_volumes` (the `_data` folders of the Docker volumes, by volume name), `redis_dir` (Redis keeps its dump here when it is installed).

### `plan_sections`

In order:

- `config`, "Panel and service settings":
  - `/etc/vps-panel` except `.env`, `agent.token`, `backup.key`, `backup-offsite.json`: certificates, app env files, the ACME account. Never the per-install secrets: the importing panel keeps its own.
  - `/etc/nginx`: only `sites-available`, `sites-enabled`, `vps-redirects`, `vps-panel-access.conf`.
  - `/etc/systemd/system` with prefix `vps-app-` or `mariadb.service.d`: the apps' units and their drop-ins, MariaDB's Docker bridge drop-in; not the provider's own units.
  - `/etc/postfix`, `/etc/dovecot`, `/etc/rspamd`, `/etc/powerdns`, `/var/lib/rspamd/dkim` whole.
  - `/etc/cron.d` with prefix `vps-panel-`; `/etc/fail2ban/jail.d` names containing `vps-panel`; `/etc/ufw` only `user.rules`, `user6.rules`; `/etc/ssh/sshd_config.d` only `00-vps-panel.conf`; `/etc/sysctl.d` prefix `99-vps-panel`; `/etc/mysql/mariadb.conf.d` only `99-vps-panel-docker.cnf`.
  - `/root/.ssh` whole: deploy keys, Host aliases, known_hosts, authorized_keys.
- `certs`, "Let's Encrypt (certbot)": `/etc/letsencrypt`.
- `mail`, "Mailboxes": `/var/vmail`.
- `apps`, "Apps": `/srv/apps` and `/var/lib/vps-panel-git`.
- `web`, "Website folders": `/var/www` except `vps-panel-acme`.
- `homes`, "Home folders of /users accounts": only when there are any.
- `docker`, "Docker volumes and Redis": the volumes' data folders and the Redis folder, only when there are any.
- `drive`, "Drive": `/srv/drive` except `restores`, only with `include_drive`.

### `Excludes`

Left out wherever they are found: rebuildable caches, and the panel's own dumps, backups and snapshots (a snapshot inside a snapshot). Paths: `SNAPSHOT_DIR`, `/var/backups/vps-panel-db-dumps`, `/var/backups/vps-panel`, `/var/lib/vps-panel`, `/srv/drive/restores` (the path or anything below it). `dir_suffixes`: directories whose path ends with one of these, by default `/.next/cache`. `with_paths` adds more paths.

### `Found`

What the walk found at one path: `Dir`, `File`, `Symlink`; `Special` (a socket, fifo or device: never copied); `OtherFilesystem` (a folder on another filesystem below the root: not descended into); `Unreadable` (could not be read; the error says why).

### `walk`

Walks one root depth first in name order, so a database file comes before its `-wal` / `-shm` siblings (the archive relies on this to skip them after a consistent copy). The visitor returns false to stop. A root that does not exist is no error: not every server has every service. An excluded root is skipped; a root that is not a directory is visited as one entry.

Implementation notes: directories are expanded in the order they were pushed; children are pushed in reverse name order so they pop in name order. Within a folder, every entry of the folder itself (files, links, specials, and each subfolder's own `Dir` entry) is visited first, in name order; then its subfolders are expanded, in name order. A `seen` set guards against expanding a folder twice. A child gone between the listing and the look (`NotFound`) is skipped: nothing to copy. A subfolder on another device than the root is reported as `OtherFilesystem` and not entered. The child filter applies only to the root's own children.

### `visit_one`

Dispatches a non-directory to `Symlink`, `File` or `Special` by its file type.

### `estimate`

Apparent size and file count of one section: bytes of regular files; folders, files and links each count as one entry.

### Tests

- `drive_only_when_asked`: the `drive` section exists only with `include_drive`.
- `secrets_and_machine_identity_are_never_planned`: no root under `/var/lib/tailscale` or `/etc/ssh/ssh_host*`, nor `/etc/ssh` itself or `/etc/shadow`; `/etc/vps-panel` never takes `.env`, `agent.token`, `backup.key`, `backup-offsite.json` but takes `certs`; `/etc/systemd/system` takes `vps-app-shop.service` and its `.d` folder but not `ssh.service` or `multi-user.target.wants`.
- `walk_follows_filters_excludes_and_order`: the `Except` filter drops `skipme`; `.next/cache` is excluded; `node_modules` is kept; `app.db` comes before `app.db-wal`; links are reported; the estimate is 5 bytes (`index.js` 2, `app.db` 2, `app.db-wal` 1).

## `agent/src/snapshot/pull.rs`

Pulling a server snapshot from another server's one-time link into `incoming/`, on the server that will import it.

curl does the transfer: resumable (`-C -` with If-Range on the file's ETag, so a changed file is never stitched onto an old part), no redirects, http(s) only. The link's secret reaches curl on stdin (`-K -`), never on its command line, and is not kept on disk: a pull interrupted by an agent restart resumes when the same link is pulled again (the part file and the client id stay in `incoming/<link id>.pull.json`).

### `PullReq`

`url`: the link without its fragment. `secret`: the fragment, the link's secret.

### `PullState`

What the pull keeps between attempts (and agent restarts), in `incoming/<link id>.pull.json` (mode `0600`). No secret. Fields: url, client id, name, size, sha256, ETag.

### `Dest`, `SNAPSHOTS`

Where a pull goes and how it talks about it: the link path prefix, the folder, the word used in messages ("snapshot"), the sidecar kind, the name check, the file name of a name, and the note logged when done. `SNAPSHOTS` is the server snapshot destination (`/api/snapshot-pull/`, `INCOMING_DIR`). Server transfers use their own (`transfer::target::PULL_DEST`, see [server-transfer.md](server-transfer.md)).

### `link_id`, `link_id_for`

The link's id when `url` is a link of that destination: http(s), a plain host (no user name or password), the exact path `<link prefix><id>` with a 22-character base64url id, no query and no fragment, nothing else. This limits what a pasted address can make this server fetch. `link_id` is `link_id_for` with `SNAPSHOTS`.

### `valid_secret`

43 base64url characters.

### `start`

Validates link and secret, refuses overlap (`export::refuse_overlap`), makes `SNAPSHOT_DIR` and `INCOMING_DIR` private, and runs task `snapshots.pull`.

### `run`

Takes the `Dest`; the state file is `<dest folder>/<link id>.pull.json`, and the messages name the destination's kind of file.

- Loads the saved state; a missing client id or a different URL starts fresh with a new random client id.
- HEAD the link: `X-Snapshot-Name`, `X-Snapshot-Size`, `X-Snapshot-Sha256`, `X-Snapshot-Format`, `X-Snapshot-Panel-Commit`, `ETag`. A name that is not a valid stem, a zero size or a sha256 that is not 64 hex digits means "the other server did not describe a snapshot (is it a vps-panel?)". A format newer than `format::FORMAT` is refused ("update this panel first"). A commit this panel does not have only logs a note (the import's preflight blocks it later).
- A file of that name already in `incoming/` is a conflict ("delete it first to pull it again").
- A different file behind the same link (or a first attempt): the name, size, sha256 or ETag differ from the saved state, so the part is deleted and the pull starts over.
- Free space on `INCOMING_DIR` must cover the rest of the file plus `MIN_FREE_BYTES` (1 GiB); unknown free space counts as enough.
- After the download the part is hashed; a size or sha256 mismatch deletes the part and the state ("the file arrived damaged ... pull it again"). Otherwise the part is set `0600`, renamed into place, and a sidecar is written with `origin` `pulled`, the created time from the name (`created_at_of`), the commit and the source host. The state file is removed.
- Then the other server is told the link is used up with a `DELETE` (best effort): a failure only logs that its link expires on its own.

### `MAX_ATTEMPTS`, `MAX_BACKOFF`

Attempts before giving up, `40`, and the longest wait between two, 60 seconds. The first wait is 5 seconds, doubling.

### `download`

Retries `curl_get`. When the server answered the whole file instead of the rest (`Get::NoResume`), the part held here is of another version: once, the part is deleted and the download starts over. A refusal ends it at once. A second no-resume, a broken transfer or a 429 waits and tries again, logging how far it got. After all attempts: "the transfer kept breaking off; the part is kept, pull with the same link again to continue".

### `Get`

`Done`; `NoResume` (curl exit 33: a range was asked for and the whole file came back); `Refused(code, why)` (a 4xx the pull cannot get past: expired, revoked, taken); `Busy` (429); `Broken(why)` (network trouble; worth another attempt).

### `curl_config`

The config fed on stdin: `header = "Authorization: Bearer <secret>"` and `header = "X-Snapshot-Client: <client id>"`. curl config syntax is a quoted value with `\"` and `\\` escaped; the secret and client id are base64url, so nothing needs escaping (`valid_secret` guarantees it).

### `curl_base`

`curl -sS --no-location --proto =https,http --connect-timeout 20 -K -`, with the agent's secret environment variables (`exec::AGENT_SECRET_ENV`) removed and `kill_on_drop`.

### `run_curl`

Runs a curl command, writing the config to its stdin, and returns exit code, stdout and trimmed stderr.

### `curl_get`

- `--fail`: an error answer (410 and the like) must never be written into the part file, which a later attempt would resume from.
- `--speed-limit 1024 --speed-time 120` (abort below 1 KiB/s for two minutes), `-C -`, `-w %{http_code}`, `-o <part>`, and `If-Range: <etag>` when one is known.
- Progress is logged every 10 seconds from the part file's size while curl runs: `progress N% | X of Y | R/s`.
- Exit 33 is `NoResume`. HTTP 416 comes from `-C -` on a part that is already whole: `Done` when the part has the full size, otherwise `NoResume`. Exit 0 with 200 or 206 is `Done`. Anything else goes through `classify`.

### `classify`

429 is `Busy`; 404 "no such link (was all of it copied?)"; 409 "another server is already pulling with this link"; 410 "the link expired, was revoked or is used up; make a new one"; other 4xx "the link was not accepted"; anything else `Broken` with curl's stderr or `HTTP <code>`.

### `Head`, `head`

HEAD with `--max-time 60 -I -w "\n%{http_code}"`; the last line is the status. Not 200 maps through `classify` to a conflict message. `Head::header` takes the last header of that name (case-insensitive).

### `curl_simple`

A body-less request (`--max-time 30 -o /dev/null -w %{http_code} -X <method>`); only 200 is success. Used for the final `DELETE`.

### `random_client_id`, `host_of`

32 random base64url characters; the host of a URL.

### `created_at_of`

The time in a snapshot's name, as RFC 3339 (the manifest's own time is inside the encrypted file, unreadable without the passphrase).

### `knows_commit`

True when the panel's source has `commit` (so it is at that commit or newer, or knows it from another branch): a non-empty hex commit and `git merge-base --is-ancestor <commit> <installed commit>` in the repo folder (`system::repo_dir()`; `HEAD` when the installed commit is not known). Note on the code: `--is-ancestor` is true only when the commit is `HEAD` or an ancestor of it, so a commit that exists only on another branch not merged into `HEAD` gives false; "knows it from another branch" holds only for a branch whose commits `HEAD` contains.

### Tests

- `only_snapshot_links_are_pulled`: https and http links are accepted; ftp, a query, a fragment, user and password, an extra path segment, another path, a short id, `file:///etc/shadow` and non-URLs are refused.
- `secrets_and_config`: 43 characters pass, 42 do not, a quote is refused; the config is two lines with the Bearer header.
- `refusals_and_times`: 410 is refused, 429 is busy, a connection reset is broken; `created_at_of` of `panel-example-com-20261127-130509Z` is `2026-11-27T13:05:09+00:00`; client ids are 32 characters.

## `agent/src/validate.rs`

Input validators shared by the handlers. Apart from `is_safe_folder_path` its functions carried no comments; their contracts are in the code:

- `validate_name`: `^[a-z0-9][a-z0-9-]{0,30}[a-z0-9]$` ("lowercase alphanumeric with hyphens, 2-32 chars").
- `is_safe_subdomain`: dot-separated labels of lowercase letters, digits and inner hyphens, at least two labels, each label 1 to 63 characters.
- `validate_acme_email`: needs `@`, a non-empty local part, a dot in the domain (Let's Encrypt rejects single-label domains) and no whitespace; the messages point at `ACME_EMAIL` in `/etc/vps-panel/.env` and `systemctl restart vps-panel-agent`.

### `clean_exec_start`

The start command of an app, as it may be written into a unit's `ExecStart=`. Every way to one goes through it: `apps::create`, `run_deploy` (also for the command kept from an existing unit), `set_entrypoint`, a received transfer (`transfer/target.rs`) and a server snapshot import. Trimmed, it must be one line without control characters, begin with the program itself (a letter, digit, `/`, `.` or `_`, optionally quoted), hold one command (no separate unquoted `;` word), close its quotes and not end with a backslash. systemd gives characters in front of the program a meaning of their own that can change how, and as whom, the command runs, and the panel promises that an app runs as `apps` inside its sandbox. Arguments are free: `;` inside a word or quotes, `--flags`, `$VAR`.

### `is_unit_path`

A folder that can stand unquoted in a unit file: no whitespace, control character, quote, backslash or `%`.

### `is_safe_folder_path`

A folder a static site may serve from. The agent creates it and runs `chown -R www-data:www-data` on it, so it must be a folder of its own under `/var/www` or `/srv/drive`: any absolute path used to be accepted, and a folder site on `/etc` or `/` would have handed the system to www-data. Rules: non-empty, at most 256 bytes, starts with `/var/www/` or `/srv/drive/`, at least one path segment after that (trailing slashes ignored), no empty, `.` or `..` segments, only ASCII letters, digits, `/`, `.`, `_` and `-`.

The ACME webroot (`nginx_template::ACME_WEBROOT`) lives under `/var/www` too; a site must not take it, so that folder and anything below it are refused.

### Tests

- `ordinary_start_commands_are_kept_as_typed`, `a_start_command_begins_with_the_program_itself`, `a_start_command_is_one_line_and_one_command`, `folders_written_into_a_unit_are_one_plain_word`.
- `folder_sites_only_under_var_www_or_drive`: `/var/www/example.com`, `/var/www/example.com/public/` and `/srv/drive/sites/blog` pass; refused: `/`, `/etc`, `/var/www` with and without slash, `..`, a double slash, `/srv/apps/app`, `/var/lib/vps-panel`, the ACME webroot `/var/www/vps-panel-acme` and below it, a space, and a relative path.
