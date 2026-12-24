# Server transfer (agent side)

My Networks > Transfer: copy chosen items (apps with their env and systemd unit, folder sites, DNS zones,
PostgreSQL and MariaDB databases, mail domains with their mailboxes and mail, SSH login keys, root's key pairs and
the deploy keys the apps clone with) from one server to another. This doc covers the agent part (`agent/src/transfer/`).
The panel screens, the signed peer routes, incoming requests and the MCP tools are in
[panel-transfer.md](panel-transfer.md).

Decisions that shape the code:

- Copy only. The source keeps everything; removing it there is a separate, later action.
- Name clashes are refused per item (app, site, zone, database, deploy key). Ports are not a clash: an app whose
  port is taken on the target gets the next free one, and its unit, env file and vhost are rewritten.
- The source picks; the target decides. The bundle carries a manifest, and the target checks every item itself
  before and during the install. Nothing in the bundle is trusted for paths: the target derives the allowed paths
  from the manifest's validated names and refuses every archive entry outside them.

The bundle is the server snapshot format (tar, then zstd, then age with a passphrase; see
[agent-snapshots.md](agent-snapshots.md)) with kind `vps-panel-transfer`. It travels by the same one-time,
resumable pull links as snapshots, under `/api/transfer-pull/<id>`.

## `agent/src/transfer/mod.rs`

Shared types, names and checks.

- Paths: bundles are made in `OUT_DIR` (`/var/backups/vps-panel-transfers`), pulled into `IN_DIR` (`incoming/`
  under it), unpacked and journalled in `STAGE_DIR` (`/var/lib/vps-panel-transfer`).
- Ids: a transfer id is 20 lowercase letters or digits (`is_valid_id`). The bundle is `xfer-<id>` with extension
  `.vpsxfer.tar.zst.age`, and the sidecar `xfer-<id>.json` sits beside it.
- `Selection`: what the person ticked: `apps`, `sites`, `zones`, `postgres`, `mariadb`, `mail` (domain names),
  `ssh_keys` (`{user, fingerprint}` of an authorized login key), `keypairs` (root's key pairs), plus `stop_apps` (stopped
  while their files are copied, for a consistent copy of SQLite files) and `keep_stopped` (left stopped after, so a
  cutover does not write to both servers). Unknown fields are refused.
- `Manifest` and items (`AppItem`, `SiteItem`, `ZoneItem`, `PgItem`, `MariaItem`, `KeypairItem`, `MailItem`,
  `SshKeyItem`): what the bundle
  holds, with the flags that say which extra files belong to an item (own vhost, certificate, redirects, git
  mirror, unit drop-in, Docker volumes and image) and the panel rows (`row` maps of the source's columns).
- `check_manifest`: run on every manifest the target reads. Names are checked by the same rules the agent uses
  when creating them; `source_dir_ok` allows only `/srv/apps/<x>`, `/var/www/<x>`, `/srv/www/<x>` and
  `/home/<user>/<x>` (one level, no dots); folder sites only under `/var/www` and `/srv/www`; deploy keys must be
  plain names. Docker volumes must be named `vps-app-<app>-...`. Mailboxes must be `<local>@<their domain>` with a
  plain local part (`mail_local_ok`), login keys need a valid Linux user name (`linux_user_ok`) and a single key line
  that starts with the key type (`ssh_line_ok`: no options such as `command=`, no control characters). An item whose
  names fail is a refusal of the whole bundle. The manifest holds no secrets: mailbox password hashes travel in
  `mail/<domain>.json` inside the encrypted bundle, so the manifest can be shown to the receiving side and to MCP.
- `KeypairItem.picked`: the key pair was ticked itself (installed even when no app of the transfer needs it).
  `MailItem.dkim_public`: the DKIM public key, so the receiver can tell an identical key from a different one.
- `app_paths`, `site_paths`, `keypair_paths`, `mail_paths`, `owned_paths`: the only paths an item may bring. A mail
  domain owns `/var/vmail/<domain>`, its DKIM key `/var/lib/rspamd/dkim/<domain>.default.key` and, when there is one,
  the standalone certificate `/etc/vps-panel/certs/mail.<domain>`. `entry_allowed`
  accepts an archive entry under `fs/` only when it is one of them, below one, or a parent directory of one;
  `..` and `.` components are refused.
- `repo_host`: the ssh alias of a `git@alias:owner/repo` URL; that alias is the deploy key the app needs.
- `rewrite_port`: replaces `127.0.0.1:<old>` in a vhost, but not when more digits follow (3000 never touches
  30001). The unit and env file go through the app handler's own `write_unit_port` and `rewrite_env_file_port`.
- `pick_port`: the wanted port when free, else the lowest free one from 3000 up, below 65000.
- `db_hints`: databases an app's env mentions (`DATABASE_URL`-style URLs and `*_DATABASE`, `DB_NAME`,
  `PGDATABASE`), shown on the pick screen as suggestions. Only names are read from env values, never sent on.
- Tests: ids and names, source folder rules, unsafe manifests refused, entry allow-list (including `..` and
  parents), exact port rewrite, DB hints, repo hosts, mailbox and login key checks, mail files owned by their domain.

## `agent/src/transfer/source.rs`

The sending side.

- `GET /transfers/inventory`: what can be picked: panel apps (with database hints, and a `problem` when the app's
  folder is outside the allowed folders), sites (with the app they route to), DNS zones, PostgreSQL and MariaDB
  databases with sizes, mail domains with their mailboxes and forwarder count, the login keys of root and of every
  user with a login shell (uid 1000 and up), and root's key pairs. Keys with options (`command=`, `from=`) are not
  listed: copying them without their options would widen what they allow. A part that fails (for example PostgreSQL is not installed) is listed in `errors`, the rest
  still shows.
- `build_manifest`: expands the selection with what an item cannot work without. An app routed by a site brings
  the site; an app whose repo is `git@<alias>:` brings the `/root/.ssh/<alias>` key pair when it and its `Host`
  block exist; an app's folder, comment, Docker volumes, vhost, certificate, redirects and git mirror come with
  it. A PostgreSQL database brings its owner, the roles in its ACL and the owners of its tables, and whether it
  uses `vector`. A MariaDB database brings the accounts with grants on it. A mail domain brings all its mailboxes
  and forwarders, its DKIM key and its standalone mail certificate. Sizes are summed into `total_bytes`.
- `POST /transfers/plan`: the manifest for a selection without making anything (id `preview`).
- `POST /transfers/export` `{id, passphrase, selection}`: task `transfers.export:<id>`. Refused while a server
  snapshot, a backup or another transfer runs (`refuse_overlap`). Stops `stop_apps`, dumps the databases
  (PostgreSQL: only role lines of the chosen roles; MariaDB: only grants on the chosen databases), saves the zones
  as `dns/<zone>.json`, mail rows as `mail/<domain>.json` (`SavedMail`: the domain's IP preference, mailboxes with
  their password hashes and quotas, forwarders), saves Docker images as `img/<app>.tar.zst`, then packs the owned paths. The apps are started
  again unless `keep_stopped` (those are disabled too, so a restart of the server does not start them), and always
  after a failure. An app that was not running before is not started. The apps that must run again are kept in
  `OUT_DIR/.stopped-<id>.json`; `startup_cleanup` at agent start starts them when packing was cut off, and removes
  what packing left.
- `apps-left-stopped.json` in `OUT_DIR`: the running apps a transfer left stopped (`keep_stopped`). `AppItem.stopped`
  (someone stopped the app, so the other server does not start it either) is false for them, so a second transfer
  starts them there. Start or Stop of the app here takes it off the list (`switched_by_a_person`). For every app that
  will stay off on the other server the manifest has a warning.
- `write_bundle`: logs through the task tracker (`log_live`) because it runs on a blocking thread.
- `GET /transfers/bundles/{name}/file`: the bundle with Range support, ETag is its sha256 (used by the pull
  link route). `GET`/`DELETE /transfers/bundles/{name}`: its sidecar, or remove it.
- Tests: only grants on the moved MariaDB databases travel, only the roles of the moved PostgreSQL databases
  travel, ssh `Host` blocks are found by their exact alias.

## `agent/src/transfer/target.rs`

The receiving side.

- `POST /transfers/check` takes a manifest (sent ahead by the source) and answers per item `ok`, `warn` or `block`
  with a reason, and `can_accept`. Blocks: an app, site, zone or database of that name exists here; an app folder
  exists and is not empty; a different deploy key of that name; a Docker volume of the app is here already; a newer bundle format; not enough disk (three times
  the bundle plus 2 GiB on `/var/lib`). Warnings: a port taken here (with the new port), a certificate for the name is here already, another CPU architecture
  for Docker images, PostgreSQL, pgvector or Docker to be installed. Ports already handed to an earlier item of the
  same transfer count as taken.
- `POST /transfers/pull` `{id, url, secret}`: pulls the bundle into `IN_DIR` with the snapshot puller
  (`PULL_DEST`), task `transfers.pull:<id>`.
- `POST /transfers/import` `{id, passphrase}`: task `transfers.import:<id>`. Runs the checks again (blocked items
  are skipped and listed), then the steps `packages`, `unpack`, `files`, `panel`, `mariadb`, `postgres`, `dns`, `mail`, `ssh`,
  `docker`, `start`. Each finished step is recorded in the journal (`STAGE_DIR/<id>.journal.json`, mode `0600`),
  and so is every object the moment it is created (placed paths, panel rows, databases, roles, accounts, zone ids,
  units, images, volumes, ports), before it is made, so running the import again continues after the last finished step and Discard
  knows exactly what to remove. On success the staging folder and the incoming bundle are deleted; the journal is
  kept for the status screen. A database that was not loaded to its end is dropped and loaded again (`next_load`,
  `loaded`); the panel rows of a site or an app go in one transaction (`insert_site`, `insert_app`).
- `unpack_blocking`: entries go into `STAGE_DIR/<id>/`. Under `fs/` only `entry_allowed` paths, and every ancestor
  of an owned path must be a directory in the archive (no symlink parents); outside `fs/` only `db/`, `dns/` and
  `img/` files. Every file is checked against the index checksums. A bundle with anything else is refused whole.
- Mail (`mail` step, after `dns`): the check blocks when the mail server is not set up here (no mail database,
  no `/etc/postfix` or no `dovecot`), when the domain or one of its mailboxes exists, when `/var/vmail/<domain>` is
  not empty, or when a different DKIM key of that name is here (an identical one is kept). A mail certificate
  already here is kept as below. The rows go in one transaction; mailboxes and forwarders from `mail/<domain>.json` are
  checked to belong to the domain. Then the ACME helper vhost (`ensure_mail_http_vhost`), the outgoing-IP rules
  (`mail_ip::domain_added`) and the mail SNI maps are refreshed and Postfix and Dovecot reloaded. DNS records are
  not touched unless the zone came in the same transfer: mail keeps going to the old server until MX points here,
  and the import says so.
- Login keys (`ssh` step): the user must exist here (else blocked). A key already authorized is left alone. The
  line is checked against its fingerprint again, appended, and the file set `0600` and owned by the user.
- `place`: moves a staged path into place; an existing path is refused (an empty directory is replaced). Owners
  are mapped by user and group name while the files are still staged; names unknown here go to root and are noted.
  Docker volumes keep their numbers. When one path of an item cannot be placed, the paths already placed for it are
  taken back (`take_back`), except one another item of the transfer uses too, such as a folder two apps share
  (`used_by_others`). Redirects or custom nginx settings left here for the same name block the item in the checks.
- `place_certificate`: a certificate already here is kept while it is valid and covers every name of the moved one;
  otherwise it is set aside in the staging and put back by Discard.
- Deploy keys: placed only when no key of that name is here, the private key is set `0600` and the public one
  `0644`; the `Host` block is appended to `/root/.ssh/config` unless one for that alias exists. A different key of
  the same name skips the apps that need it.
- App services are written here, never installed as sent (`write_own_unit`, before `place`). For a Node app the unit
  comes from this server's template (`own_unit`), so it runs as `apps` in the standard sandbox; only the start
  command is taken from the sent unit, and it must pass `validate::clean_exec_start`. For a Docker app the settings
  file must be readable and pass `validate_spec` (`own_docker_spec`), and the unit is rendered from it. An app that
  fails this is skipped with the reason. Extra unit settings of the sender (`unit_dropin`) are not copied; the
  import notes it.
- The `Host` block of a deploy key is rebuilt by `own_host_block`: exactly one alias, the key's name, with HostName,
  User, Port, IdentitiesOnly and that key as IdentityFile. Anything else is not added to `/root/.ssh/config` and the
  import says so.
- `apps.pre_restart_command` is not taken over: an admin chooses it again here, from this server's approved commands.
- What is not judged: the apps' own code, the web server settings of moved sites and apps, database contents and login
  keys. Accepting trusts the sending server with those, and the card and `transfers.accept` say so.
- Ports: `apply_port` rewrites the unit, env file and vhost of an app that was given a new port.
- `insert_row`: panel rows are inserted with only the columns both servers have. Folders are matched by name
  (created when missing); redirect ids are new.
- PostgreSQL: missing roles are created (with their password hashes); roles that exist here are never altered.
  MariaDB: missing accounts are created with their hashes, only grants on the moved databases are applied.
- DNS: each zone is inserted in one MariaDB transaction (`insert_zone`, refused if the name exists), then records
  pointing at the source's IPv4/IPv6 are moved to this server's addresses.
- `start`: daemon-reload, enable and start the units, `nginx -t` and reload; results per item are logged. An app that was
  stopped on the source (`AppItem.stopped`) stays stopped.
- `POST /transfers/manifest` `{id, passphrase}`: opens a pulled bundle and returns its manifest (checked with
  `check_manifest`), so the panel can compare it with the request that was accepted before it imports.
- `GET /transfers/{id}/status`: whether the bundle arrived, and the journal.
- `POST /transfers/discard` `{id}`: refused while the import runs and after it finished (remove items one by one
  then). Runs as the task `transfers.discard:<id>`; a request that takes longer than 50 seconds is told that it goes
  on in the background. Otherwise undoes what the journal records: units, containers and images, volumes, mail domains (with their
  mailboxes and forwarders) and the helper vhosts made for them, added login keys, placed paths, the added
  `Host` blocks, zones, PostgreSQL databases and roles, MariaDB databases and accounts, panel rows; then deletes the
  staging folder and the bundle. What could not be removed stays in the journal and is reported.

Tested in a container with nginx, MariaDB, PostgreSQL and a live Node app: a full round trip (app answered on the
new server on a reassigned port, env and DB contents intact, zone records, panel rows, folder and comment), name
clashes blocked, an import stopped halfway by a failing DNS step resumed, and a half-installed transfer discarded
leaving nothing behind. Mail and keys: a mail domain with a mailbox, a forwarder, its maildir and DKIM key, login
keys of root and of a second user, and a root key pair went across with owners (`vmail`, `_rspamd`, the user) and
modes intact, and a Discard took all of it back out.

## `agent/src/transfer/cutover.rs`

What happens after a transfer: bringing over mail that arrived late, and removing the items from the source.

- `Manifest.sync_since` (unix seconds) marks a mail sync bundle. `check_manifest` refuses one that holds anything
  but mail, and `/transfers/check` and `/transfers/import` refuse sync bundles, so a sync can never be installed as
  a transfer (and the other way round: `/transfers/mailsync/import` refuses a bundle without `sync_since`).
- `POST /transfers/mailsync/export` `{id, passphrase, domains, since}` (source, task `transfers.mailsync:<id>`):
  each domain must be a mail domain here. Walks `/var/vmail/<domain>` and copies the message files (`cur/` and
  `new/` of every folder, plus `maildirfolder` markers; never `tmp/`, Dovecot index files or dot files) whose
  ctime or mtime is at or after `since` into a bundle `xfer-<id>` under `msync/<domain>/…`. Every file is in the
  index with its checksum. A message that a mail program renames or deletes meanwhile is found under its new name or
  left out (`copy_message`). The panel uses the time of the last finished sync (or of the transfer) minus 10 minutes.
- `POST /transfers/mailsync/import` `{id, passphrase}` (target, task `transfers.mailsync-import:<id>`): every
  domain must be a mail domain here. Unpacks only regular files under `msync/` into
  `STAGE_DIR/<id>-msync`, checks every checksum, then places each file under `/var/vmail/<domain>/` unless the
  same file or the same message (the file name before `:`, so a message whose flags changed counts as the same)
  is in that folder's `cur/` or `new/` already. New folders are made `0700`, files `0600`, all owned by `vmail`.
  Nothing is ever overwritten or deleted. The last log line says how many files were added and skipped.
- `POST /transfers/remove` (source, body: the manifest of a finished transfer, task `transfers.remove:<id>`):
  refused while a reset or another transfer step runs. `plan_for` turns the manifest into a Server reset plan
  (apps with their data, sites, mailboxes and the domains' forwarders, zones, MariaDB and PostgreSQL databases,
  login keys) and runs it with the reset's own handlers (`server_reset::run`). MariaDB accounts are removed only
  when every grant they have is on a moved database (`keep_grant`); others are kept and logged. PostgreSQL roles
  are dropped one by one and kept when PostgreSQL refuses (they still own or may use something here). Then the
  mail domains (row only once no mailbox or forwarder is left; maildir, DKIM key, mail certificate and helper
  vhost; SNI maps, Postfix, Dovecot and nginx reloaded) and the key pairs (kept while an app here still clones
  with them; files and the `Host` block removed). The panel sends only the items the target installed, and the
  zones only when asked.

Tested with two panels on one machine: a mail sync added a message that arrived after the transfer and skipped
the one already there; a removal took out the app, the mailbox and the mail domain with its files.

## Changes to shared code

- `agent/src/snapshot/pull.rs`: `Dest` describes where a pull goes (link prefix, folder, wording, kind, name
  checks); `SNAPSHOTS` is the snapshot one and `link_id_for` / `run` take a `Dest`. See
  [agent-snapshots.md](agent-snapshots.md).
- Helpers made `pub(crate)` for reuse, behaviour unchanged: `snapshot/import.rs` (zone rows, `move_path`,
  `move_children`, user and group lookups, `host_blocks`, `install`), `snapshot/inventory.rs` (`source`),
  `snapshot/dumps.rs` (`role_of`, `dump_to_zst`), `handlers/apps.rs` (`write_unit_port`, `rewrite_env_file_port`,
  `unit_port`), `handlers/postgres.rs` (`psql_query`, `psql_query_on_db`, `psql_exec`), `handlers/ssh.rs`
  (`authorized_keys_path`, `read_user_file`, `fingerprint`, `has_key_with_fingerprint`, `drop_authorized_line`,
  `chown_for_user`), `handlers/mail.rs` (`ensure_dkim_key`).
