# Agent mail handlers

This is the per-file reference for the agent's mail handlers: `agent/src/handlers/mail.rs` (mail domains, mailboxes, the postmaster@ forwarder, the mail DNS records and the ACME helper vhost), `agent/src/handlers/mail_aliases.rs` (forwarders) and `agent/src/handlers/mail_check.rs` (the live outgoing-mail and per-domain DNS checks). It holds what the source comments of these files used to say, anchored to the symbol each fact belongs to. `docs/INTERNALS.md` is the overview; read it first for how the panel, the agent and the host fit together.

## `agent/src/handlers/mail.rs`

Mail domains (`mail.virtual_domains`), mailboxes (`mail.virtual_users`), the automatic postmaster@ forwarder (`mail.virtual_aliases`), the MX / SPF / DKIM / DMARC / mail host records written into the panel's PowerDNS database, the DKIM key files Rspamd signs with, and the port-80 nginx helper vhost that lets Let's Encrypt validate `mail.<domain>`. Constants: `MAIL_DB` = `mail`, `PDNS_DB` = `pdns`, `DKIM_DIR` = `/var/lib/rspamd/dkim`, `DKIM_SELECTOR` = `default`. `MAIL_SCHEMA` is `mail_schema.sql`, included at compile time.

### `CreateDomain`

- `issue_ssl` (default `true`, via `default_true`): get a cert covering `mail.<name>` as part of the create. The panel passes `false` when it is about to issue the site cert itself, which carries `mail.<name>` as a SAN: there is no point ordering two certs.

### `DomainRow`

- `ip_preference`: `default` | `ipv4` | `ipv6`, the IP protocol this domain's outgoing mail prefers (`mail_ip.rs`, `mail_ip::Preference`).

### `CreateMailbox`

`quota_mb` defaults to `1024` (`default_quota`). `password` is optional; when absent a random one is generated (`random_password`).

### `CreateDomainResp`

- `ssl_task_id`: the task ordering a cert that covers `mail.<name>`, or `None` when one already does or the caller passed `issue_ssl: false`.

### `MailSslResp`

- `task_id`: `None` when a valid cert already covers `mail.<name>` (nothing to do).

### `mail_conn`

Opens a pooled MariaDB connection and `USE`s the `mail` database. On success it runs `migrate_mail_schema` first. When the database does not exist (MariaDB error 1049, `is_unknown_database`) it bootstraps it with `ensure_mail_schema` and reconnects.

### `migrate_mail_schema`

Columns added after the first release. `ensure_mail_schema` only runs when the database is missing, so a server installed earlier never sees a changed `mail_schema.sql`: this brings its tables up to date, once per agent start (guarded by the `MAIL_MIGRATED` flag, set only when the ALTER succeeds; a failure is logged as a warning and retried on the next connection). `ADD COLUMN IF NOT EXISTS` makes it a no-op afterwards. It adds to `virtual_domains`:

- `ip_preference VARCHAR(8) NOT NULL DEFAULT 'default'`.
- `ip_forced TINYINT(1) NOT NULL DEFAULT 0`: the IPv6 choice was made with force, so it stands whatever the domain's SPF record says (`mail_ip.rs`). It is `0` for every existing row: which earlier choices were forced was never stored.

### `ensure_mail_schema`

Creates the `mail` database (`utf8mb4`, `utf8mb4_unicode_ci`) and runs each statement of `MAIL_SCHEMA` (split on `;\n`), once per agent process (`MAIL_INITIALIZED`).

### `create_domain`

Order of work:

1. Normalise the name (trim, strip a trailing dot, lowercase), then validate it with `crate::validate::is_safe_subdomain`. SECURITY: this must happen BEFORE the name touches any filesystem path or nginx template. Unlike every other domain entry point (`dns::create_zone` calls `is_valid_zone`, `sites::create` calls `is_safe_subdomain`), `create_domain` previously normalised only with trim/lowercase. The name flows into:
   - the nginx vhost body (`server_name mail.{name};`) and its on-disk path `/etc/nginx/sites-available/mail.{name}`: a newline, `{`, `}` or `/` would let an attacker inject root-run nginx directives or traverse the path;
   - `openssl genrsa -out /var/lib/rspamd/dkim/{name}.default.key`: a `../` would write a root-owned key to an arbitrary directory.

   `is_safe_subdomain` is anchored and rejects `/`, `..`, whitespace, `{`, `}` and any non-FQDN byte, closing all three at once. The handler is reachable via the public MCP tool `mail.create_domain` and any panel session, so the agent must be the enforcement point regardless of UI-side checks. A refused name is a 400 "mail domain must be a valid FQDN (lowercase letters, digits, hyphens and dots only; no '/', '..', spaces or newlines)".
2. `INSERT ... ON DUPLICATE KEY UPDATE id = id` into `virtual_domains`. `affected_rows()` is 0 when the domain was there already: the panel calls this before every new mailbox. Only a newly created domain gets `ensure_postmaster` (its problem is logged as a warning).
3. `ensure_dkim_key`; `dkim_status` is `ok` or `failed: <error>`.
4. Only when a DKIM key was obtained: `publish_mail_records` with the public key: `Ok(true)` sets `records_published`; `Ok(false)` (no zone for the name in PowerDNS) adds the note "DKIM key generated. Add zone '<name>' on the Domains page to auto-publish records." (which `publish_for_new_zone` later honours); an error adds `record publish failed: <e>`.
5. Ensure the minimal HTTP vhost for `mail.<tenant>` exists (`ensure_mail_http_vhost`) so ACME HTTP-01 validation succeeds when a cert renewal includes the `mail.<tenant>` SAN. Without it the order gets a 404 on the challenge path, the per-tenant cert never gets issued, which in turn leaves the Postfix/Dovecot SNI maps empty and breaks IMAP/SMTP TLS for the tenant. Best-effort: a failure is surfaced in the `note` field ("nginx mail.<name> helper vhost setup failed: <e>") so the operator sees it (and logged), but does not fail the whole call.
6. Get `mail.<d>` a cert it can actually present. Either the tenant's site cert is re-issued with the mail SAN, or a standalone `mail.<d>` cert is ordered through the helper vhost above; the SNI maps are rewired when the task lands (`ssl::spawn_mail_cert_task`). Skipped when the caller is about to issue the site cert itself (`createSiteAction` passes `issue_ssl=false`): that cert carries `mail.<d>` because the tenant row now exists. In that case the SNI maps are regenerated right away (`ssl::regenerate_mail_sni`) in case a covering cert already exists.
7. For a newly created domain only, on a server that sends over IPv6: is the new domain's SPF record fit for it (`mail_ip::domain_added`, whose note, if it has one, is appended)? This runs after the records above were written, so a zone hosted here already answers with them.

`note` is all notes joined with spaces.

### `ensure_ssl`

`POST /mail/domains/{name}/ssl`: make sure a valid cert covers `mail.<name>` and Postfix/Dovecot present it. The Domains page's "Issue SSL" button on a mail row calls this; it is also the repair path for a tenant whose site cert was issued before the mail domain existed. The name is validated with `is_safe_subdomain` (else `invalid mail domain`); a name that is not in `virtual_domains` is a 409 Conflict "`<name>` is not a mail domain yet - add it on the Mailboxes page first". It then runs `ensure_mail_http_vhost`, because the helper vhost is what answers the HTTP-01 challenge for `mail.<name>`, and `ssl::spawn_mail_cert_task`. `already_covered` is true when no task was spawned and `ssl::mail_cert_plan` says `MailCertPlan::Covered`.

### `ensure_mail_http_vhost`

Idempotently installs a minimal port-80-only nginx vhost for `mail.<tenant>` (`/etc/nginx/sites-available/mail.<tenant>`, symlinked from `/etc/nginx/sites-enabled/mail.<tenant>`, mode `0o644`) that serves the panel's ACME webroot (`nginx_template::ACME_WEBROOT`) on `/.well-known/acme-challenge/`. Required so Let's Encrypt's HTTP-01 challenge can validate the `mail.<tenant>` SAN when a cert renewal includes it.

Mail traffic does NOT pass through nginx: Postfix/Dovecot bind 25/465/587/993 directly and serve their own cert via SNI. This vhost is purely an ACME-validation surface; its only `location /` returns 404, so no real traffic ever lands there.

Idempotent: when the file already exists with byte-equal content and the symlink is in place, it is a no-op (no write, no nginx reload).

It only acts when nothing else serves `mail.<tenant>` over HTTP:

- A panel site on that name (webmail; detected by `/etc/nginx/sites-enabled/site-mail.<tenant>` existing) answers the challenge path itself. The helper's file sorts before `site-mail.<tenant>` in `sites-enabled`, so nginx gave the helper port 80 for the name and `http://mail.<tenant>` was a 404 instead of the site. So when the site exists and the file at the helper path is the helper, the helper (link and file) is removed and nginx is reloaded if `nginx -t` passes; either way it returns.
- An app on that name, or a vhost made by hand, lives in the very file the helper is written to. It used to be replaced by the helper, taking the app offline, on every certificate order and renewal check. Now a file there that is not the helper (`is_mail_helper_vhost`) is left alone.

Rollback: if `nginx -t` (`nginx::test_config`) fails after the write, the helper file is what changed, so it is rolled back so the agent never leaves nginx unable to reload because of its write: the symlink is removed if it was just made, and the file is removed only if the agent wrote it fresh (a pre-existing file the operator may have customised is not deleted; an older helper that was just rewritten keeps the new content). The `nginx -t` error is returned. Otherwise `systemctl reload nginx`.

### `is_mail_helper_vhost`

Is this vhost file the ACME helper (any version of it), going by the marker on its first line: it starts with `# vps-acme-helper:`.

### `mail_helper_vhost_body`

The helper's file. Its first line is the `# vps-acme-helper:` marker comment (in full: `# vps-acme-helper: HTTP-01 challenge for the mail.<tenant> SAN.`); the marker matches the hand-written vhost the manual setup installs for the primary VPS host, so `sites::list` classifies the file as "external" (no panel-managed delete UI), consistent with that existing convention. The body's own header comment lines repeat that mail traffic does not pass through nginx (Postfix/Dovecot bind 25/465/587/993 directly and serve their own cert via SNI) and that the vhost only exists so Let's Encrypt can validate the `mail.<tenant>` identifier over HTTP-01. It listens on `80` and `[::]:80`, `server_name mail.<tenant>`, serves `location ^~ /.well-known/acme-challenge/` from `ACME_WEBROOT` (`default_type "text/plain"`, `allow all`, `try_files $uri =404`) and `location / { return 404; }`.

### `ensure_dkim_key`

Ensures `DKIM_DIR` (mode `0o750`), and generates `<DKIM_DIR>/<domain>.default.key` with `openssl genrsa ... 2048` when missing, chmod `0o640`, chowned to `_rspamd:_rspamd` when that user and group exist (best effort). Returns the public key as one base64 line from `openssl rsa -pubout` (PEM armour lines dropped); an empty result is an error (`empty pubkey`).

### `postmaster_target`

Where postmaster@<domain> forwards to: the email of the panel's first admin (`SELECT email FROM users WHERE role = 'admin' ORDER BY id LIMIT 1` in the panel database), the person who runs this server. Trimmed and lowercased; `None` without an `@`.

### `address_domain`

The domain part of an address (after the last `@`), without a trailing dot; empty when there is no `@`.

### `target_problem`

Why mail forwarded to `target` would not arrive, or `None` when it can. Once postmaster@ has a forwarder, Postfix accepts mail for it. If the target then cannot receive, every DMARC report and every spam with a forged sender comes back as a bounce from this server (backscatter, which gets servers blocklisted). Without the forwarder that mail was refused at RCPT and the sender kept it.

Parameters: `myhostname` is Postfix's own host name, when it could be read. `here` is `None` when the target's domain is not a mail domain of this server, else whether that exact address has a mailbox or a forwarder here.

Every refusal reads "not made: the admin email `<target>` cannot receive mail (`<why>`). Set the first admin's email to an address that receives mail." Refused:

- a domain that is not a full domain name (no dot, a leading dot, or `..`): "its domain is not a full domain name";
- a TLD reserved for documentation, tests and local networks (RFC 2606, RFC 6761, RFC 6762), which never have mail delivered to them (`LOCAL_TLDS`): `invalid`, `example`, `test`, `local`, `localhost`, `localdomain`, `internal`: "its domain is reserved for tests or local networks";
- `example.com`, `example.org`, `example.net` and their subdomains (`EXAMPLE_DOMAINS`): "its domain is reserved for examples";
- `here == Some(false)`: "`<domain>` is a mail domain of this server, with no mailbox or forwarder of that name";
- `here == None` and the domain equals `myhostname` (case-insensitive, trailing dot and whitespace ignored), "it is this server's own mail host name, which takes no mail here": the installer's default admin email is `admin@<Postfix's myhostname>`. Postfix takes mail only for localhost and the mail domains, so mail to its own name finds this server again and bounces ("loops back to myself"). Any other name, the panel host with an outside MX among them, is delivered wherever its MX says.

`here == Some(true)` is always fine.

### `postfix_myhostname`

Postfix's own host name (`postconf -h myhostname`, trimmed, trailing dot removed, lowercased) when mail to it would come back to this server: it has no MX record of another name, so its A record (this server) is used. `None` when Postfix is not there to ask, or when the name's mail goes to an outside MX (`dig +short +time=3 +tries=1 MX <name>`, judged by `mx_elsewhere`): the panel host with its mail at an outside provider is a fine target, although Postfix's myhostname is the panel host whenever one is set.

### `mx_elsewhere`

`dig +short MX` lines (e.g. `10 mx.example.net.`) name a mail host other than `name` itself (second field, trailing dot removed, lowercased).

### `only_forwards_to`

True when the forwarder rows of an address all go to `target` (case-insensitive, trimmed) and there is at least one: the forwarder `ensure_postmaster` made, nobody having added to it since.

### `ensure_postmaster`

Makes postmaster@<domain> a forwarder to the panel's admin when the domain has neither a mailbox nor a forwarder by that name, nor a catch-all that takes it already. Every mail domain needs the address (RFC 5321), and its DMARC record sends the daily reports there: without it they bounced ("User unknown in virtual mailbox table"). It is an ordinary forwarder, changed or removed under Mailboxes. Nothing is made when the admin email cannot receive mail. Returns why the domain is still without one, if it is (database errors become that string too).

- No admin email: "the panel has no admin email to forward it to". A target equal to `postmaster@<domain>` itself: nothing to do, `None`. A domain not in `virtual_domains`: `None`.
- A catch-all (`@<domain>`) counts as already taking it: Postfix looks up the full address before `@domain`, so a postmaster row would take the domain's postmaster and DMARC mail away from where its owner sends the rest.
- `here` for `target_problem`: `None` when the target's domain is not a mail domain here; otherwise whether the target has a mailbox, a forwarder, or a catch-all of the admin's domain (which receives the address too).
- `postfix_myhostname` is only asked when `here` is `None`: only a name that is not a mail domain here can be Postfix's own.
- Known, accepted consequence: when the admin's email is a mailbox on this server, the sender login map (alias destinations may send as the source) lets that mailbox send as postmaster@ of every domain. Accepted: the admin runs the server and its mail already.

### `postmaster_once_admin_address_exists`

Called when an address just got a mailbox (`create_mailbox`) or a forwarder (`mail_aliases::create`). When that address is the admin email itself, or a catch-all of its domain (which receives it too): until then `ensure_postmaster` refused it as a target, so its own domain, made a mail domain first, has no postmaster@ yet, and neither creating the domain nor the backfill runs again for it. It runs now for that domain; a problem is only logged, the address having been made either way.

### `drop_automatic_postmaster`

A mailbox postmaster@<domain> was just made. The forwarder `ensure_postmaster` made with the domain would go on sending a copy of everything to the panel's admin, so it is deleted, as long as it still forwards only there (`only_forwards_to`). One with other destinations was changed by someone and stays. So does one that points at an earlier admin email, after the admin's email changed: accepted, and it can be removed under Forwarders.

### `backfill_postmasters`

Once per server: postmaster@ for the mail domains made before it was made with each new one. Completion is recorded in the panel's `settings` table under key `mail.postmaster_backfilled` (value `done`); afterwards a forwarder the operator removed stays removed. MariaDB may still be starting, so listing the domains is tried up to 6 times, 10 seconds apart; if it never succeeds the backfill gives up for this start. While the admin email cannot receive mail no domain gets one: the first problem `ensure_postmaster` reports for any domain (that one among them, or a database error) is logged, the loop stops without recording completion, and the backfill runs again at the next start.

### `publish_for_new_zone`

A zone was just created for a name that is a mail domain already (the mail came first, its DNS elsewhere): its MX, SPF, DKIM and DMARC go in now, as `create_domain`'s note promised. Without this the zone was served with no mail records until someone ran Reconcile, and mail from it failed SPF and DKIM. Returns what went wrong, if anything (`mail records for <zone>: ...` or `DKIM key for <zone>: ...`); `None` also when the name is not a mail domain, and when the `mail` database cannot be reached or read (nothing is published then and nothing is reported).

### `publish_mail_records`

Writes the mail records into the zone of `domain` in the `pdns` database. Returns `Ok(false)` when there is no such zone.

- IPv6 follows the zone (`dns.rs`, `dns::zone_ipv6_on`): with IPv6 on, `mail.<d>` gets its AAAA and SPF its `ip6:` term; switched off, neither, and this server's are taken away. A zone that only counts as off keeps what it has (`dns::removes_ipv6` on the stored choice), because the panel calls this before every new mailbox. So the SPF IPv6 address is this server's v6 when on; none when the stored choice removes it; otherwise whatever own `ip6:` the current SPF record carries (`dns::spf_own_ip6`).
- DKIM: `default._domainkey.<d>` TXT `"v=DKIM1; k=rsa; p=<pubkey>"`.
- SPF: `dns::format_spf(v4, v6)` at the apex.
- DMARC: `_dmarc.<d>` TXT `"v=DMARC1; p=none; rua=mailto:postmaster@<d>"`. It starts in monitor mode; the operator ramps to quarantine/reject once DKIM and SPF pass reliably for every outbound source. `reconcile_zone` writes the same policy, so the two code paths agree.
- With IPv6 on but no own IPv6 address to name, an SPF record that is already there stays as it is, with its `ip6:` term (`reconcile_zone` does the same).
- MX `mail.<d>` priority 10; `mail.<d>` A this server's v4 when known; the AAAA of `mail.<d>` through `dns::mail_host_ipv6` when IPv6 is on or being removed, unless `mail.<d>` is a CNAME (`dns::cname_at`).

All TXT/record writes use TTL 3600 and set `disabled = 0`.

### `upsert_txt_prefixed`

Upserts the TXT record whose content starts with `prefix` (`v=spf1`, `v=DMARC1`, `v=DKIM1`, quoted or not). Other TXT records at the same name (site verification tokens, Microsoft 365) are left alone. It used to update the first TXT at the name whatever it was, so adding a mail domain could overwrite a verification record or leave two SPF records. A name that is a CNAME gets no TXT (logged warning).

### `upsert_record`

Upserts the one record of a name and type (content, prio, TTL 3600, enabled); skipped with a warning when the name is a CNAME.

### `lookup_uid` / `lookup_gid`

User and group ids by name (`nix`); `None` on non-unix builds.

### `list_mailboxes`

Every mailbox (`id`, `email`, `quota_mb`) by email, plus `server` = `config.panel_host`.

### `mailbox_parts`

Splits and checks a mailbox address; returns (email, local, domain), lowercased and trimmed. Its parts name the maildir (`/var/vmail/<domain>/<local>`, Dovecot's `%d/%n`), so anything that could step outside that directory is refused. The local part is 1 to 64 characters of ASCII letters, digits and `.`, `_`, `-`, `+`, not starting or ending with `.` and without `..`; the domain must pass `is_safe_subdomain`. An address without `@` is a 400 "email must contain @"; any other refusal is a 400 "invalid email address". Also used by `mail_aliases.rs`.

### `create_mailbox`

Hashes the password (`doveadm_hash`; a random one when none was given, returned as `initial_password`). The domain must already be in `virtual_domains` (404 otherwise). Plain INSERT: creating an address that already exists must fail (MariaDB 1062 becomes 409 "`<email>` already exists. Use Edit to change its password or quota."), not silently replace the owner's password and quota (it used to, via `ON DUPLICATE KEY UPDATE`). For a `postmaster` local part it runs `drop_automatic_postmaster`; a failure there is only logged, because the mailbox exists either way and a forwarder left in place only means the admin still gets a copy, which can be removed under Forwarders. Then `postmaster_once_admin_address_exists`.

### `update_mailbox`

Optional new password (hashed) and/or quota, by email.

### `mailbox_usage`

Size of `/var/vmail/<domain>/<local>` (0 when it does not exist). `du -sb` prints `<bytes>\t<path>`; the leading integer is the maildir size in bytes, including Dovecot index/control files alongside the actual messages, which is the right thing to enforce against quota. `usage_mb` is rounded UP to the next whole MB (`(bytes + 1_048_575) / 1_048_576`) so the "+ 1 MB" floor in the UI can never round down past actual usage.

### `DeleteMailboxResp`

- `maildir_trash_id`: the Files > Trash entry now holding the mailbox's maildir, restorable for 30 days. `None` when the mailbox had no mail on disk.
- `forwarders_removed`: forwarders removed with the mailbox: the ones on its address and the ones that delivered to it.

### `remove_forwarders_of`

Removes the forwarders that name a deleted mailbox, as source or as destination (`DELETE FROM virtual_aliases WHERE source = ? OR destination = ?`). They used to stay: mail to the deleted address was still forwarded, and a mailbox created later under the same address would have received what other addresses still forwarded to the old one. On failure the error tells the operator the mailbox was deleted but its forwarders were not, and to remove the forwarders that name it under Forwarders on the Mailboxes page.

### `delete_mailbox`

- The row is only the login. The mail itself stays on disk, and a mailbox created later under the same address would inherit it, so the maildir is moved to the trash (`files::trash_system_path`). An address that fails `mailbox_parts` never gets a path built from it: only its row and forwarders are deleted (warning logged, maildir left alone). An address with no real directory (`is_real_dir`, a symlink does not count) likewise deletes only row and forwarders.
- Ordering: the mail first, the login after. The trash can refuse the maildir (on a mail volume of its own it has to be copied, and may not fit next to the trash); with the row deleted first the mailbox was then gone while its mail stayed where the next mailbox under this address finds it. A refusal aborts with nothing deleted (`mail_not_trashed`).
- If the row delete fails, it is retried once on a fresh connection: the connection may have gone stale while a large maildir was copied. If that fails too, the error says the mail is in the trash (with the entry id) but the mailbox still exists and can still log in without its mail; delete again to finish, or restore the mail from Files > Trash.
- Mail that arrived between the two steps made Dovecot create the folder again; nothing more can arrive once the row is gone, so a reappeared maildir is trashed too (or a warning says where it still is).
- Finally `remove_forwarders_of`.

### `mail_not_trashed`

The maildir did not go to the trash, so nothing was deleted: say so. The trash's own refusal (`AgentError::Conflict`) is a sentence for the operator and keeps its status (409): its text is kept, trimmed, a full stop added unless it already ends in `.`, `!` or `?`, then " The mailbox `<email>` was not deleted." Any other error becomes "The mail of `<email>` at `<maildir>` could not be moved to the trash, so the mailbox was not deleted: `<e>`".

### `doveadm_hash`

Produces a SHA512-CRYPT hash in the same format that `doveadm pw -s SHA512-CRYPT` emits, e.g. `{SHA512-CRYPT}$6$rounds=5000$salt$hash` (5000 rounds, `sha_crypt`). Done in-process (on a blocking thread) so the agent does not require Dovecot to be installed just to create a mailbox row.

### `random_password`

18 random bytes, URL-safe base64 without padding.

### Tests

- `MAILHOST` = `vps-1.provider.example.co`: Postfix's myhostname on a test server.
- `postmaster_is_forwarded_only_to_an_address_that_receives_mail`: an outside mailbox (with or without a known myhostname) and one hosted here that exists are accepted. The installer's defaults and other names that take no mail are refused, each message naming the target and "Set the first admin's email": `admin@localhost`, `admin@vps-panel.local`, `admin@server.localdomain`, `admin@box.internal`, `admin@x.invalid`, `admin@site.example`, `admin@site.test`, `admin@example.com`, `admin@mail.example.org`, `admin@example.net.`, `admin@.co`, `admin@a..co`. A domain merely ending in a reserved word is a real one (`ops@myexample.com` passes).
- `an_mx_of_another_name_takes_the_host_names_mail_elsewhere`: pins `mx_elsewhere` for an outside MX, an MX of the name itself, and empty output.
- `postfix_own_host_name_takes_mail_only_as_a_mail_domain_of_its_own`: the installer's default `admin@<myhostname>` loops back to this server ("own mail host name"), also with a differently cased, padded, dotted myhostname. Made a mail domain here, the name is judged by its mailboxes (`Some(true)` passes, `Some(false)` says "no mailbox or forwarder"). Any other name is delivered by its MX: the panel host with mail at an outside provider, or a server where Postfix could not be asked (`None` myhostname), passes.
- `a_hosted_domain_without_that_address_is_refused`: the message names "`<domain>` is a mail domain of this server".
- `address_domain_takes_the_part_after_the_last_at`.
- `only_the_untouched_automatic_forwarder_is_recognised`: a duplicate row from a race (same admin, different case) is still only the admin; empty, another destination, or an extra destination is not.
- `a_maildir_the_trash_did_not_take_leaves_the_mailbox_and_says_so`: the trash's own refusal keeps its words and its status (409), with the full stop added or kept; anything else that went wrong with the move names the maildir, "so the mailbox was not deleted", and the cause.
- `only_the_acme_helper_is_recognised_as_the_helper`: an app deployed on `mail.<tenant>` has the same file name (`# vps-app:webmail` first line) and is not the helper; neither is a hand-made vhost or a missing file.
- `mailbox_parts_lowercases_real_addresses` and `mailbox_parts_refuses_anything_path_like` (`../x@a.com`, `a/b@a.com`, `..@a.com`, `.a@a.com`, `a.@a.com`, `a..b@a.com`, `a@../etc`, `a@a.com/..`, `a@b`, `noat`, `@a.com`, `a@`, `a b@a.com`).

## `agent/src/handlers/mail_aliases.rs`

Forwarders: rows in `mail.virtual_aliases`, which Postfix's `virtual_alias_maps` reads. `source` is a full address (a forwarder) or `@domain` (the domain's catch-all: any address there that is neither a mailbox nor a forwarder of its own). One row forwards to one destination, so a source with three destinations has three rows.

The map query (`install.sh`, `update.sh::enable_forwarders`) also returns a mailbox's own address, so a forwarder on a mailbox keeps a copy there and a catch-all never takes mail meant for a real mailbox.

### `MAX_DESTINATIONS`

`20`. More than this many destinations on one source is a mailing list, not a forwarder.

### `CreateAliasResp`

- `added`: destinations added; ones already forwarded to are skipped.

### `list`

`GET /mail/aliases`: every row, ordered by the source's domain, then source, then destination.

### `alias_source`

Checked, lowercased source and its domain. `@example.com` is the catch-all (domain checked with `is_safe_subdomain`, else 400 "invalid domain"); anything else goes through `mail::mailbox_parts`.

### `alias_destinations`

Checked, lowercased destinations: no blanks, no repeats, never the source ("`<email>` cannot forward to itself"). Each must pass `mailbox_parts` ("not an email address: ..."); at least one ("add an address to forward to") and at most `MAX_DESTINATIONS` ("at most 20 addresses per forwarder").

### `create`

`POST /mail/aliases`. The source's domain must be a mail domain here (400 "`<domain>` does not receive mail here yet: create a mailbox on it first"). Each destination not already forwarded to from that source is inserted. Afterwards `mail::postmaster_once_admin_address_exists`: a forwarder on the admin email lets it receive mail, so its domain can now get the postmaster@ forwarder that was refused before.

### `delete`

`DELETE /mail/aliases/{id}`; 404 when no row had that id.

### Tests

- `sources_are_an_address_or_a_domain_catch_all`: lowercasing and trimming of both forms; refuses `@`, `@../etc`, `sales`, `sales@`, `a b@example.com`, `@exa mple.com`.
- `destinations_are_deduplicated_and_never_the_source`: case-folded duplicates and blanks are dropped in order; the source in another case, an empty list, a non-address, and 21 destinations are all refused.

## `agent/src/handlers/mail_check.rs`

Live checks for outgoing mail: is each IP protocol fit to send from (`GET /mail/ip-check`), and are one domain's DNS records right for both (`GET /mail/domains/{name}/dns-check`).

Everything is looked up at public resolvers with `dig`, the way a receiving server sees it, never through this server's own resolver or `/etc/hosts`. Every lookup has a timeout. A lookup that cannot be made (no `dig`, no network) becomes a check item that says so, never an error response. Read-only: nothing here changes DNS or Postfix.

### Constants

- `DKIM_SELECTOR` = `default`.
- `RESOLVERS` = `1.1.1.1`, `8.8.8.8`, `9.9.9.9`, tried in turn: the next one is asked when one does not answer, and once more when the first has nothing (it may still hold "no such record" from before the record was added).
- `DIG_TIMEOUT` = 4 s for one `dig` run; `dig` itself waits 2 seconds for an answer (`+time=2`).
- `SPF_SWEEP_TIMEOUT` = 12 s: the SPF lookups for all mail domains together.
- `CHECK_TIMEOUT` = 25 s: a whole family or domain check.

### `Status`, `MailCheckItem`, `item`

`ok` / `warn` / `fail` (serialised lowercase). An item has a stable `id`, a `label`, a status and a `detail` sentence.

### `MailIpFamilyCheck`

- `ready`: the address is known and no check failed (`is_ready`).

### `MailIpCheck`

- `helo_host`: the name Postfix introduces itself with (myhostname).

### `MailDomainDnsCheck`

- `managed`: the zone is served from this panel's PowerDNS, so Reconcile repairs it.

### `not_ready_message`

What stops IPv6 from being chosen, for the 409 of the settings endpoints: "IPv6 is not ready to send mail from." plus the first failed item's detail and, when more failed, " (N more: run the check to see them.)".

### `Lookup`

- `Records`: A and AAAA give addresses; MX host names, best priority first; TXT the text with its quoting removed; PTR and NS host names; SOA the primary name server, then the serial. Names are lowercase without the trailing dot.
- `Empty`: the resolvers answered: there is no such record.
- `Failed`: no answer could be had; the reason, as a sentence fragment.

`BoxFut` is the boxed `Send` future type the resolver and the recursive SPF evaluation return.

### `Resolver`

Public DNS as the checks see it. A trait so the checks run in tests against a table of answers. `lookup(name, rtype)`: `rtype` is A, AAAA, MX, TXT, NS, SOA or PTR; for PTR `name` is the address.

### `Dig`

`dig` against the public resolvers. Answers are cached for the run (`cache`, keyed by lowercased name and type), and once lookups turn out to be impossible (`down`) the rest fail at once instead of each waiting for its own timeout.

`Dig::query`, per resolver in `RESOLVERS` order:

- records found: returned; an empty answer: remembered, and a second empty answer returns `Empty` (the next resolver is asked once more first);
- `dig` not found on the system: the whole run is marked down with "dig is not installed on this server (apt install bind9-dnsutils)";
- no reply from this resolver (`dig` exits with 9, or the `DIG_TIMEOUT` passes): ask the next; any other `dig` failure also moves on to the next resolver but does not count as "no reply";
- after all resolvers: one empty answer gives `Empty`. When no resolver answered at all, the run is marked down ("this server could not reach a public DNS resolver"), because the rest of the run would only wait for the same timeouts. Anything else is about this one name: "dig could not look up `<name>`".
- A name `dig_args` refuses fails at once ("`<name>` is not a name that can be looked up") without running `dig` and without marking the run down.

### `dig_args` / `is_dig_name`

Builds `+short +time=2 +tries=1 @<resolver>` then `-x <addr>` for PTR (the name must parse as an IP address) or `-t <type> -q <name>` for A, AAAA, MX, TXT, NS, SOA; any other type is refused. `is_dig_name` allows at most 253 characters (trailing dot ignored), labels of 1 to 63 bytes of letters, digits, `-` and `_`, not starting with `-`. This keeps `dig` from ever being handed a name it would read as an option (see the tests).

### `parse_dig_short`

The records in `dig +short` output; blank and `;` lines (dig's error messages) are skipped. A lookup that goes through a CNAME prints the CNAME target first; only lines of the asked type are kept (A and AAAA must parse as addresses, TXT lines must start with a quote and are `unquote_txt`ed, SOA must parse with `parse_soa_short`, and only the first SOA line is kept). For MX, `0 .` is a null MX (the domain takes no mail) and is dropped; MX hosts are sorted by priority. PTR/NS lines that are addresses, contain whitespace or end in `.arpa` are dropped. Consecutive duplicates are removed.

### `parse_soa_short`

A 7-field SOA line: returns the primary name server (lowercase, no trailing dot) and the serial; every numeric field must parse.

### `unquote_txt`

`"v=DKIM1; k=rsa; p=MIIB..." "...rest"` becomes the text: a TXT record longer than 255 bytes comes as several quoted strings that belong together. Inside quotes, `\` escapes the next character, and `\DDD` (three decimal digits) is that byte; with fewer than three digits, or a value over 255, the backslash is dropped and the digits are kept as text.

### `Spf`

- `NoRecord`: the domain has no SPF record.
- `Multiple`: more than one SPF record: receivers then use none of them.
- `Broken`: the record is there but receivers cannot use it (syntax, more than ten lookups, an include without a record).
- `Unknown`: a lookup failed, so the answer is not known.

`SpfOutcome::record`: the domain's SPF record, when it has exactly one.

### `is_spf`

A TXT is an SPF record when it is `v=spf1` or starts with `v=spf1 ` (case-insensitive).

### `Term` / `parse_term`

One term of an SPF record; `None` when it is not valid. `Mechanism::prefix` and `prefix6` are the prefix lengths after the mechanism: `/n` and `//n` (both forms, e.g. `/24//64`). `Redirect` is `redirect=`; `Modifier` is `exp=` and unknown modifiers: nothing to evaluate. A missing qualifier is `+`.

### `in_cidr`

Address-in-network test for matching families (prefix clamped to 32 / 128, `/0` matches all); mixed families never match.

### `spf_check` / `spf_eval`

Would a receiver that checks SPF accept mail for `domain` from `ip`? Evaluates the record as RFC 7208 says: first match wins, ten DNS lookups at most (one shared counter across includes and redirects). `exists`, `ptr` and macros are not followed: they never match here.

- A term that needs DNS (`a`, `mx`, `include`, `exists`, `ptr`, `redirect`) counts against the limit of ten; the eleventh gives `Broken("it needs more than 10 DNS lookups")`.
- `a` and `mx`: a failed lookup makes the result `Unknown` (the reason); no record simply does not match. The A/AAAA lookups of the MX hosts do not count against the limit separately.
- For `a` and `mx` the length that applies is the one for the address family being checked (`/n` for IPv4, `//n` for IPv6, else a full host). `mx` follows at most 10 MX hosts.
- `include`: a pass matches; fail, softfail and neutral do not match; an included domain with no record or multiple records makes the record `Broken("include:<d> has no usable SPF record")`; anything else (broken, unknown) is passed up.
- `a`, `mx`, `include` with a macro (`%`) in the target, `exists` and `ptr` are not followed (they do not name fixed addresses): they spend a lookup and do not match.
- An unknown mechanism, an invalid `ip4`/`ip6` argument or an `include` without a domain is `Broken("\"<term>\" is not valid SPF")`. `ip4` and `ip6` use the `/n` length for either family (a full host when absent).
- A matched term's qualifier gives the result: `-` Fail, `~` SoftFail, `?` Neutral, else Pass. When nothing matched, a `redirect=` without a macro is followed (no record or multiple records there is `Broken("redirect=<target> has no usable SPF record")`); otherwise Neutral.

### `spf_words`

How a receiver treats a result that is not a pass, in words: "allowed", "refused, -all", "marked as suspicious, ~all", "neither allowed nor refused", "no SPF record", "more than one SPF record", or the broken/unknown reason.

### `Family`, `join_names`

`Family::rtype` is A or AAAA. `join_names` shows at most 5 names, then " and N more".

### `ipv4_address_item`

Is the IPv4 address the records publish this server's, and the one mail really leaves from? `addrs.ipv4` is that address (`server_ip::resolve_ipv4` has the rule), `addrs.source4` what the kernel would send from, and `addrs.bind4` what Postfix is set to. Id `address`, label "Public IPv4 address". In order:

- No address: Fail.
- Receivers judge mail that goes through a relay host (`relayhost` set) by the relay's address: what this server sends from does not matter then, so the send-address checks below (the hand-set bind address, the released pin, `Pin` and `CannotPin`) only apply when sending direct (`relayhost` empty). The foreign-hostname Warn applies either way.
- `Bind4::ByHand` to a different public address: Fail, telling the operator to point the panel hostname at that address or remove the setting (`postconf -X smtp_bind_address && systemctl reload postfix`); the panel does not change a setting made by hand. A private address set by hand leaves through NAT: nothing to say.
- `pin4_gone`: Postfix is still pinned to an address that has left the server, so IPv4 mail can stay queued: Fail, saving Settings > Mail releases it.
- The panel hostname resolves to an address not on this server (`facts4.foreign()`, a proxy in front of the panel or the name still pointing at another server): Warn; a record that still names that address makes mail fail SPF, so run Reconcile on each domain.
- `Ipv4Source::Pin` (left alone the server would send from another address): Ok when Postfix is pinned to the published address by the panel (`Bind4::Ours`) or by hand; otherwise Fail, telling the operator to save Settings > Mail so Postfix gets `smtp_bind_address`.
- `Ipv4Source::CannotPin`: Fail with the reason; point the panel hostname at the default source address, then Reconcile each domain.
- Otherwise Ok: on an interface, or behind NAT (no public address of its own, so the panel takes it from the panel hostname).

### `ipv6_address_item`

Id `address`, label "Public IPv6 address". Ok when the address was chosen under Settings > DNS & SSL > IPv6 (Postfix sends over IPv6 from it only). When the lookup found no AAAA for the panel hostname just now, the address is still kept because Postfix is pinned to it (`mail_ip::mail_ipv6`): Warn. When Postfix is not sending over IPv6 for every domain (`sends_ipv6` false), it still does so for the ones set to IPv6 with "Use IPv6 anyway", and the detail then says it sends their mail from the address rather than all mail. Ok when it is the address the panel hostname publishes. Fail with `ipv6_missing`'s reason, or "This server has no public IPv6 address."

### `ptr_item`

Id `ptr`, "Reverse DNS (PTR)". Ok when a reverse name equals the HELO name; Warn when it is another name (receivers trust a server more when the two match: set it at the hosting provider); Fail when there is none (Gmail and others refuse such mail, `550 5.7.25`; the panel cannot set it); Fail when the lookup failed.

### `HeloZone` / `hosted_aaaa_fix`

`HeloZone` is the zone on this panel the HELO name is in, and whether it has IPv6 on. `hosted_aaaa_fix` says what publishes `name`'s AAAA for `addr` when its zone is on this panel: the zone's IPv6 switch, not a record added by hand (with IPv6 off the next Reconcile would take that away again). Off: switch IPv6 on (Domains > zone > IPv6). On: run Reconcile if the name has no AAAA there; public DNS can take up to an hour to follow.

### `fcrdns_item`

Does a reverse name resolve back to the address (forward-confirmed reverse DNS)? `forward` holds the lookup of each reverse name (up to 3 are looked up by the callers). Id `fcrdns`, "Reverse name resolves back". Fail with nothing to check when there is no reverse name. Ok when any name resolves back. Otherwise Fail (receivers that check this refuse the mail, Gmail `550 5.7.25`), with the fix: set the reverse DNS at the hosting provider, and either `hosted_aaaa_fix` (IPv6, the first reverse name is the HELO name, and its zone is here) or ", or add the record `<name> <A|AAAA> <addr>`."

### `helo_item`

Id `helo`, "HELO name resolves". For IPv6 in a zone on this panel, the zone's switch publishes the record, so a missing or wrong AAAA (the lookup answered) is a Fail with `hosted_aaaa_fix`; a failed lookup falls through to the generic Fail below. Otherwise: Ok when it resolves to the address; Fail with "Change its A/AAAA record"; Fail with "Add the record ... or set a panel hostname that has one (Settings > Panel hostname)"; Fail when the lookup failed.

### `reverse_dns_items`

Reverse DNS of an IPv6 address as the outgoing mail check sees it: its PTR record, and whether that name resolves back. Used for the IPv6 checks of a mail domain (`ipv6.rs`).

### `spf_sweep_item`

SPF of every mail domain against one address. Id `spf`, "SPF covers the address". `results` pairs each domain with its outcome; a domain missing from it was not reached in time. `held` are the domains Postfix keeps off this address meanwhile (`mail_ip::held_domains`), `off` the zones on this panel with IPv6 switched off, whose mail domains it keeps off it too. `forced` are the domains set to IPv6 with "Use IPv6 anyway": their mail leaves from the address whatever their record says, so the record is their owner's concern and no reason to keep every other domain off it.

- No domains: Ok "No mail domains yet."
- Pass is fine; NoRecord, Unknown or not reached count as unknown; anything else is refused.
- When every refused domain is forced, held or off: Warn, not Fail. Held to IPv4, their mail never leaves from this address; forced, it leaves from it whatever the record says; neither is a reason to keep every other domain off it. A forced choice is never held, not even in a zone with IPv6 off, so forced domains are told apart first (a forced domain that is also in `off` is said to be forced, never switched off); the rest are split into switched-off (in `off`) and SPF-held. The sentences come in the order forced ("Use IPv6 anyway": Postfix sends their mail from it all the same and receivers may refuse it; run the DNS check for the record to publish), SPF-held ("Until it does, Postfix sends mail from those domains over IPv4 only"; run the DNS check), switched-off ("IPv6 is off for ... under Domains, so ... Postfix sends ... mail over IPv4 only").
- Any other refused domain: Fail (receivers refuse or distrust it; run the DNS check for the record to publish). This is what blocks the family.
- Unknown only: Warn (run the DNS check to see why). Otherwise Ok.

### `spf_sweep`

The SPF record of each domain checked against `ip`, 6 at a time (`buffer_unordered(6)`) and for `SPF_SWEEP_TIMEOUT` at most; a domain not reached by then is left out.

### `FamilyCtx`

What the IPv6 checks know besides the address: the domains Postfix holds to IPv4 (`held`), the zones with IPv6 off (`off`), the ones set to IPv6 with force (`forced`, see `spf_sweep_item`) and the zone of the HELO name on this panel (`helo_zone`). IPv4 uses the default (empty) context.

### `family_check`

The checks for one protocol, in order `address`, `ptr`, `fcrdns`, `helo`, `spf`. `address_item` is the finding about the address itself; without an address nothing else can be checked. When the mail domains could not be read, the SPF item is a Warn naming why; an address that does not parse gives "Not checked."

### `bounded_family_check`

`family_check` with an overall limit (`CHECK_TIMEOUT`), so a slow network cannot hold the request open. On timeout: not ready, the address item plus a Fail `dns` item "The lookups took too long. Try again in a moment."

### `mail_domain_names`

All mail domain names, or the error as a string.

### `forced_domain_names`

The mail domains set to IPv6 with "Use IPv6 anyway" (`ip_forced != 0` and preference `ipv6`). Empty when the database cannot be read: then nobody is excused (`spf_sweep_item`).

### `zone_of`

The zone among `zones` that `name` is a name in: the deepest one, as PowerDNS answers from it (walks up the labels, lowercase, trailing dot ignored).

### `switched_off_zone`

The HELO name's zone when IPv6 was switched off for it under Domains. Only a stored choice counts (`stored == Some(false)`): a zone from before the choice existed counts as off when its apex has no AAAA for this server, though the HELO name may still have its own, and the live check judges that.

### `zone_states` / `helo_zone` / `helo_zone_switched_off`

`zone_states` reads every zone's IPv6 state (`dns::own_ipv6s_quick`, `dns::zone_ipv6_states`). `helo_zone`: the zone on this panel the HELO name is a name in, and whether it has IPv6 on; it never creates the pdns database (this runs at agent start). `helo_zone_switched_off`: that zone when IPv6 was switched off for it (`switched_off_zone`).

### `off_held`

The zones with IPv6 off whose mail domains Postfix holds to IPv4: only on a server with IPv4 to hold them to (`mail_ip::settle`); empty without IPv4.

### `ipv6_check`

Is IPv6 fit to send from? The settings endpoints ask this before they let IPv6 be chosen. The `dig` passed in keeps the answers for the caller's own lookups afterwards. The domains set to IPv6 with force are read from the database and do not count against it (`ipv6_check_excusing`).

### `ipv6_check_excusing`

`ipv6_check` with the forced domains given by the caller: the agent asks it before it opens IPv6 to every domain, with the choices as they are about to be stored. Their own SPF records do not keep the other domains off the address.

### `ip_check`

`GET /mail/ip-check`: both families checked concurrently with one shared `Dig`; the IPv6 side gets the held, off, forced and HELO-zone context, IPv4 none.

### `DomainCtx`

What a domain's records are checked against:

- `ipv4`, `ipv6`: the addresses mail leaves from, and that the records should name.
- `own_ipv6s`: every global IPv6 address of this server: an AAAA for any of them still reaches it.
- `zone_ns`: the zone's NS records in this panel's PowerDNS; `None` when the zone is not hosted here.
- `parent_zone`: a zone hosted here that the domain is a name in.
- `dkim_key`: the public key Rspamd signs this domain's mail with.
- `foreign_v4`: the address the panel hostname resolves to when that is not this server (`Ipv4Facts::foreign`). Records written before the panel told the two apart carry it.
- `ipv6_route`: how Postfix sends this domain's mail while it sends over IPv6; `None` while it does not.
- `ipv6_off`: the domain is a zone on this panel with IPv6 switched off: its records are checked for IPv4 only.

`records_v6`: the IPv6 address the domain's records should name: none for a zone with IPv6 off. `fix(managed, record)`: what to do about a wrong or missing record, `record` being the record as it should be: managed, "Run Reconcile on `<d>` (Domains > `<d>`) to set it: ... Public DNS can take up to an hour to follow."; in a parent zone here, add it in that zone; else add it where the DNS of the domain is hosted. `remove_at(managed)`: where a surplus record is removed (Domains > zone > DNS records, or where the DNS is hosted).

### `Ipv6Route`

What Postfix's per-domain table does with a domain (`mail_ip.rs`):

- `Held`: held to IPv4: its SPF record did not allow the IPv6 address when the table was built.
- `Forced`: set to IPv6 with force: never held.
- `Free`: over IPv6 whenever the server default or the domain's choice says so, and as the fallback otherwise.

### `mx_item`, `a_item`

`mx`: Ok listing the hosts; Fail with no MX (fix `<d> MX 10 mail.<d>`); Fail on lookup failure. `a` ("Mail host A record"): Warn when this server's IPv4 is unknown; Ok when it resolves to this server; Fail when it resolves elsewhere, saying when the address is the panel hostname's foreign one; Fail with no A record; Fail on lookup failure.

### `aaaa_item`

"Mail host AAAA record". Ok when an AAAA is this server's chosen or any own IPv6 address. An AAAA pointing elsewhere is a Fail: in a managed zone the fix is to remove it first and then Reconcile, because Reconcile never touches an AAAA that points elsewhere (with IPv6 on it then adds `mail.<d> AAAA <v6>`); unmanaged, the record to set; with no IPv6 to name (IPv6 off or none on the server), just remove it. No AAAA: Warn with the record to add when the records should name IPv6; Ok when IPv6 is off for the domain (Domains > `<d>` > IPv6) or the server does not use IPv6 for mail. Lookup failure: Warn.

### `spf_item`

"SPF record". The wanted record is `dns::format_spf(ipv4, records_v6)`. With neither address known: Warn "Not checked". The outcome for IPv4 (else IPv6) decides first: NoRecord, Multiple (keep one, remove the others), Broken: Fail; Unknown: Warn. Then each address the records should name must Pass; Unknown for one of them is a Warn; any other result is a Fail naming the receiver's treatment (`spf_words`) and, when the record names `foreign_v4` in an `ip4:` term, that it is the panel hostname's address and not this server. Ok lists the allowed addresses.

### `ipv6_route_item`

Id `ipv6`, "Outgoing mail over IPv6", always Warn, or `None` when there is nothing to say (no IPv6 address, no route, or the record allows the address and nothing holds the domain). What Postfix does with the domain's mail while its SPF record and the IPv6 address do not agree. `spf6` is the record checked against the IPv6 address just now; Pass or NoRecord counts as allowed, Unknown or not checked as unknown. Cases in order: held with IPv6 off (switch IPv6 on); forced with IPv6 off and not allowed; free with IPv6 off and not allowed (Postfix does not keep its mail on IPv4 yet: save Settings > Mail again); held but now allowed ("Nothing stands in the way now"); held and unknown (looked up again when Settings > Mail is saved and when the agent starts); held (publish the SPF record, then save again); forced and not allowed (publish the record or choose another protocol); free and not allowed (publish the record, or save again so the domain is sent over IPv4 only until the record is right). Forced or free with the record allowed or unknown gives `None`.

### `dkim_public_key`

The `p=` value of a DKIM record (tag name case-insensitive), without whitespace.

### `dkim_item`

"DKIM record" at `default._domainkey.<d>`. Fail when this server has no key (`/var/lib/rspamd/dkim/<d>.default.key`): its mail goes out unsigned. Ok when a published key equals the one the server signs with; Fail when not (receivers reject the signature) or when there is no record; Warn on lookup failure.

### `dmarc_item`

"DMARC record" at `_dmarc.<d>`; the record offered is `"v=DMARC1; p=none; rua=mailto:postmaster@<d>"`. One `v=DMARC1` record: Ok; none: Warn (Gmail and Yahoo expect one from anyone who sends them much mail); more than one: Fail (receivers then use none); lookup failure: Warn.

### `domain_checks`

Every check for one domain; returns whether Reconcile can repair it, and the items in order `ns` (only when it warns), `mx`, `a`, `aaaa`, `spf`, `ipv6` (only when it has something to say), `dkim`, `dmarc`.

- A zone in the panel only helps when the domain is delegated to it: when the public NS records name none of the zone's NS records, `managed` is false and an `ns` Warn says the internet does not see the records kept here (set them where the DNS is hosted, or point the domain at this server's name servers at the registrar). When the public NS lookup finds nothing or fails, a zone hosted here still counts as managed.
- Without an MX, the host the panel would point it at (`mail.<d>`) is checked, so everything that is missing shows up in one run. Otherwise the best MX host is checked.
- The A, AAAA, both SPF checks, DKIM and DMARC lookups run concurrently. The IPv6 SPF outcome is not given to `spf_item` when IPv6 is off for the domain.

### `domain_dns_check`

`GET /mail/domains/{name}/dns-check`. The name is trimmed, its trailing dot removed and lowercased; 404 when it is not a mail domain. `dkim_key` is read with `dns::read_dkim_pubkey` (`None` when it cannot be read). `ipv6_route` is set only while Postfix sends over IPv6 (`sends_ipv6`): `Forced` when `ip_forced` and preference `ipv6`, `Held` when in `addrs.held`, else `Free`. `parent_zone` is only looked up when the domain is not a zone itself. A zone on this panel with IPv6 off: its records name no IPv6 address (`ipv6_off`). Bounded by `CHECK_TIMEOUT`; on timeout `managed` is whether the zone is here and the only item is the `dns` Fail ("DNS lookups") "The lookups took too long. Try again in a moment."

### Tests

- `Table`: public DNS as a table, (name, type) to answer; anything else is empty. `failing` makes a lookup fail with "no resolver".
- `dig_output_is_read_per_record_type`: a CNAME on the way prints its target first; MX sorted with the null MX dropped; classless reverse delegation answers PTR with a CNAME into `.arpa` first, which is skipped; dig's `;;` error lines yield nothing.
- `dig_is_never_handed_a_name_it_would_read_as_an_option`: names like `-f/etc/shadow`, `+tcp`, `@203.0.113.9`, `-x`, names with spaces, empty, `.`, `a..b`, `mx.-evil.com` are refused for every type; `ANY` is refused; PTR needs an address; pins the exact argument lists.
- `a_crafted_answer_fails_the_lookup_without_running_dig`: such names fail and do not mark the run down.
- `an_soa_answer_keeps_the_primary_name_server_and_the_serial`, `a_long_txt_record_is_put_back_together`, `spf_terms`, `cidr_matching`.
- `the_panels_spf_record_covers_what_it_names_and_nothing_else`: a zone written before the server had IPv6 (no `ip6`, mail host has no AAAA) passes IPv4 and fails IPv6; after Reconcile on a server with a published IPv6 address it passes that address only; the mail host's AAAA alone covers the address through `mx`.
- `spf_includes_redirects_and_broken_records`: when the include does not match, its `-all` is not the answer, the outer `~all` is (SoftFail); redirect, multiple records, no record, a missing include, a typo'd mechanism, `?all`.
- `spf_stops_at_ten_lookups_and_reports_failed_ones`: a chain of 12 includes is Broken; a failed MX or TXT lookup is Unknown.
- `v4_addrs`: what the IPv4 address item is told; `interfaces` are device and address, and connections leave from the first.
- `the_ipv4_address_item_says_whose_address_dns_has`: the usual server; behind NAT the public address is on no interface; the panel hostname behind a proxy, or still pointing at the old server (the panel publishes this server's own address and says whose the other one is, Warn); no address at all (Fail).
- `the_ipv4_address_item_says_whether_postfix_is_pinned`: two public addresses with the panel hostname on the second: pinned by the panel or by hand to it (Ok); not pinned yet, or pinned to the address the name had before (Fail); pinned to an address that has left the server since (Fail); could not be pinned (Fail, point the hostname at the default); set by hand to another public address, the operator's to change (Fail with `postconf -X smtp_bind_address`); by hand to a private address, which leaves through NAT (Ok); the kernel's choice not known, nothing is claimed (Ok); with a relay host the address this server sends from does not matter (Ok).
- `a_family_is_ready_when_every_check_passes`: item order `address`, `ptr`, `fcrdns`, `helo`, `spf`, for both families.
- `no_ptr_means_not_ready_and_the_message_says_what_to_do`: the usual state of a new VPS (an address, no reverse DNS); pins the `550 5.7.25` and hosting-provider wording and `not_ready_message` with "1 more".
- `a_ptr_that_does_not_resolve_back_fails_and_a_generic_one_warns`: a provider reverse name that is not the HELO name and does not resolve back gives Warn on `ptr`, Fail on `fcrdns`, not ready; a provider name that does resolve back is accepted, with a hint (Warn on `ptr`, Ok on `fcrdns`, still ready).
- `one_domain_whose_spf_leaves_the_address_out_blocks_the_family`: one domain whose record leaves the IPv6 address out is a Fail naming that domain (and not a domain without SPF), and the family is not ready; a domain with no SPF record at all is a warning, not a block.
- `without_an_address_or_without_dns_nothing_is_ready`: no dig, or no network, makes every lookup fail, and that is not "ready".
- `a_domain_with_all_records_for_both_protocols_passes`: order `mx`, `a`, `aaaa`, `spf`, `dkim`, `dmarc`.
- `a_zone_from_before_ipv6_is_told_to_reconcile`: SPF without `ip6` and a mail host without AAAA, what an old zone looks like once the server gets an IPv6 address; the same zone on a server without IPv6 is fine as it is.
- `a_domain_hosted_elsewhere_gets_the_exact_records_to_add`; and a zone in the panel that the registrar does not point at is not managed (Reconcile would change records nobody sees).
- `wrong_records_are_failures`: Reconcile leaves an AAAA that points elsewhere alone, so it has to go first; an AAAA left behind on a server that has no IPv6 (any more) is a Fail to remove.
- `records_with_the_panel_hostnames_foreign_address_are_called_that`: the panel hostname behind a proxy at `104.16.1.1`, the zone written while the panel took that for this server's address; any other wrong address is just "not to this server".
- `the_domain_check_says_when_a_domain_is_held_to_ipv4_and_what_to_fix`: the SPF record lacks the IPv6 address this server sends from. Held: the `ipv6` item says so (Warn, "Outgoing mail over IPv6"), and the SPF item above it (a Fail) has the record to publish (item order now includes `ipv6` after `spf`); not held yet (the record changed after Postfix was set up), forced, the record right again but the hold still in place, the lookup failing; nothing to say when the record allows the address and nothing holds the domain, or Postfix does not send over IPv6 at all, or there is no IPv6 address.
- `domains_held_to_ipv4_do_not_keep_ipv6_from_being_ready`: both held gives a Warn naming them; one not held, its mail can leave from the address, gives a Fail.
- `a_domain_with_ipv6_off_is_checked_for_ipv4_and_told_where_the_switch_is`: what a zone with IPv6 off publishes; nothing fails, since no AAAA and no `ip6` is what off means; held to IPv4 for it, the switch is named, not Reconcile; with IPv6 on, the same records still ask for Reconcile.
- `a_helo_name_in_a_zone_here_is_published_by_the_switch`: right already, a name hosted elsewhere, or IPv4 behave as before; when the reverse name that does not resolve back is the HELO name, the zone's switch is named.
- `the_ipv6_address_item_says_the_address_was_chosen`; automatic and kept because Postfix is pinned to it gives Warn, as before.
- `domains_with_ipv6_off_do_not_keep_ipv6_from_being_ready`: not held and not off, it blocks, as before.
- `a_domain_set_to_ipv6_anyway_does_not_keep_ipv6_from_being_ready`: forced in a zone with IPv6 off is never held, so it is not said to be; not excused, it blocks as before; nor does the excuse cover a domain that is neither held nor forced.
- `only_a_zone_switched_off_takes_the_helo_name_off_ipv6`: a zone from before the choice existed, without an AAAA at the apex, counts as off but the HELO name may have an AAAA of its own, so it does not count; switched off under Domains counts; the deepest zone answers for the name; a name in no zone here gives `None`.
- `the_dkim_key_is_compared_without_whitespace`.
