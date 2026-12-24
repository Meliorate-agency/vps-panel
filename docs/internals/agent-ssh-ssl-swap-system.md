# Agent handlers: SSH, SSL, swap, system

This is the per-file reference for `agent/src/handlers/ssh.rs`, `agent/src/handlers/ssl.rs`, `agent/src/handlers/swap.rs` and `agent/src/handlers/system.rs`. It holds what the source comments of these files used to say (the source carries no comments any more), anchored to the symbol each fact belongs to. `docs/INTERNALS.md` is the overview; read it first for how these handlers fit into the agent and the panel.

## `agent/src/handlers/ssh.rs`

The SSH server settings (Settings > SSH server: port, idle timeout, password login, root login) and the per-account SSH key management (authorized_keys lines, panel-generated keypairs, raw `authorized_keys` and `~/.ssh/config` editing), with a lockout guard on every change that could leave nobody able to log in over SSH.

### Constants

- `SSHD_CONFIG_PATH` = `/etc/ssh/sshd_config`.
- `PANEL_DROPIN_PATH` = `/etc/ssh/sshd_config.d/00-vps-panel.conf`. Every SSH server setting the panel changes lives in this drop-in. Ubuntu's sshd_config starts with `Include /etc/ssh/sshd_config.d/*.conf` and sshd keeps the FIRST value it reads for a directive, so a file that sorts first wins over the cloud-image drop-ins (`50-cloud-init.conf`, `60-cloudimg-settings.conf`) and over sshd_config itself. The panel used to edit sshd_config directly, which lost to those drop-ins: the toggle said password login was off while a drop-in kept it on.
- `DROPIN_HEADER`: the two `#` lines written at the top of a new drop-in ("Managed by vps-panel (Settings > SSH server). Sorts first in sshd_config.d, so these values win over the other files.").
- `SSHD_JAIL_PORT_PATH` = `/etc/fail2ban/jail.d/zzz-vps-panel-sshd-port.conf`. Exists because fail2ban's sshd jail only bans on port `ssh` (22) unless told otherwise.
- `ROOT_LOGIN_MODES` = `yes`, `prohibit-password`, `forced-commands-only`, `no` (the accepted `PermitRootLogin` values).

### `SshServerConfig` (GET response)

- `port`: the FIRST port sshd listens on.
- `idle_timeout_minutes`: minutes without traffic before sshd closes a session (`ChannelTimeout session=`); `0` = never.
- `password_auth`: `PasswordAuthentication`.
- `permit_root_login`: `PermitRootLogin`, one of `yes | prohibit-password | forced-commands-only | no`.

### `SshServerConfigUpdate` (PUT body)

All fields optional except `force`. `force` (serde default `false`) = save although nobody could log in over SSH afterwards (skips the lockout check in `config_set`).

### `Effective`

The settings sshd actually runs with (parsed from `sshd -T`): `ports`, `idle_timeout_minutes`, `password_auth`, `kbd_interactive`, `permit_root_login`, `keys_on` (`PubkeyAuthentication`), `authorized_keys_files` (the `AuthorizedKeysFile` patterns, not yet expanded), and the user and group rules (`AllowUsers`, `DenyUsers`, `AllowGroups`, `DenyGroups`).

### `config_get`

Answers `Effective` reduced to `SshServerConfig`; port falls back to `22` when `sshd -T` listed none.

### `effective_ports`

`pub(crate)`. The ports sshd listens on, for callers that must keep SSH reachable (enabling UFW, denying a port). It returns sshd's own ports (from `sshd -T`) plus, as in `install.sh`, any port set on `ssh.socket` (a drop-in on the socket wins over what `sshd -T` reports, so its port has to be added). Falls back to `[22]` when neither can be read.

### `socket_ports` / `parse_socket_ports`

`socket_ports` returns nothing unless `systemctl is-active --quiet ssh.socket` succeeds, then parses `systemctl show ssh.socket -p Listen`. `parse_socket_ports` reads one `Listen=[::]:2222 (Stream)` line per address: strips the ` (Stream)` suffix, takes the text after the last `:` as the port, dedups. Non-port lines (a unix socket path, an empty `Listen=`) are skipped. Test `socket_ports_from_systemctl_show` pins: `[::]:2222` gives `[2222]`; `0.0.0.0:22` + `[::]:22` + `/run/x.sock` gives `[22]` (deduped, socket path ignored); `Listen=` gives empty.

### `effective_config`

Runs `sshd -T`, which prints the merged config after every Include, so drop-ins are accounted for. Reading sshd_config alone showed values a drop-in had overridden. Before running it, it ensures `/run/sshd` exists (mode `0o755`, error ignored): sshd will not parse its config without its privilege separation directory, which systemd only creates while `ssh.service` runs, and with socket activation that is not until the first connection. A failing `sshd -T` becomes `AgentError::Invalid("could not read the sshd config (sshd -T): ...")`.

### `dump_values` / `parse_effective`

`dump_values` returns every value of a key in the `sshd -T` dump, key matched case-insensitively. `parse_effective`:
- `PermitRootLogin`: missing or `without-password` maps to `prohibit-password`, because `sshd -T` prints the older alias of prohibit-password. Other values pass through lowercased (`no` stays distinct, test `effective_config_keeps_root_login_no_distinct`).
- `password_auth` / `kbd_interactive` are true unless the value is exactly `no`.
- `idle_timeout_minutes` from `session_timeout_minutes` over every `channeltimeout` value (`channeltimeout none` gives 0).
- `authorized_keys_files` splits every `authorizedkeysfile` value on whitespace.
- Test `effective_config_from_sshd_dump` pins: ports `2222, 22` in dump order, `without-password` to `prohibit-password`, both auth flags off, `session=30m` to 30.

### `LoginPolicy`

How sshd lets accounts in, as far as the panel changes it. `passwords`: typing a password works, through `PasswordAuthentication` OR, via PAM, `KbdInteractiveAuthentication`. `keys`: a key works. `root_login`: `PermitRootLogin`. Derives `PartialEq` so "nothing about logging in changed" is a plain comparison.

### `LoginAccount`

An account with a login shell: `name`, `uid`, `has_password`, `key` (is there a key that opens a shell) and `allowed` (do sshd's user and group rules let it in). The last two are a `Way`: `No`, `Maybe`, `Yes`. `Maybe` is what the panel cannot be sure of: a key limited to addresses (`from=`), a key whose private half is on this server itself, a key file that cannot be read, a rule with a host in it (`user@host`).

### `can_log_in`

Non-root (`uid != 0`): a key, or a password while passwords are allowed. Root: `yes` = key or password; `prohibit-password` = key only; anything else (`no`, and `forced-commands-only`, which runs a key's fixed command, never a shell) = no. Never better than `allowed`. `best_way` is the best answer over all accounts. A `Match` block in sshd's config is not looked at.

### `lockout_reason`

Why a change from `before` to `after` is refused without `force`: some account can log in over SSH now and none could afterwards. Turning password login off, or tightening root login on a server where only root logs in, while nobody had a key did exactly that. A change that takes no way in away is never refused: it returns `None` when the policies are equal, when nobody could log in before (as far as the panel can tell), or when someone still can after. When the best way left is only a `Maybe`, the message says so (`unsure_way`) and asks for the key of the operator's own computer first. The message picks the cause in this order: passwords off ("password login would be off and no account that may log in has a key in authorized_keys"); root now `prohibit-password` ("root would need a key and has none ..."); otherwise "root could no longer log in, and no other account has a password or a key". It always ends with "Add an SSH key first. The panel terminal would still work." Answered as `AgentError::Conflict`.

Tests: `a_change_that_takes_the_last_way_in_is_refused` pins, for a fresh VPS (root with a password and no key), that each of passwords off, `prohibit-password` and `no` is refused with its own message; that root's key does not help once root login is `no` or `forced-commands-only` (but does for `prohibit-password` with passwords off); that another account keeps SSH usable by its password or by its key; and that a service account with a shell and a locked password (uid 114, no password, no key) is no way in. `a_change_that_takes_no_way_in_is_not_refused` pins: no login change (a port or timeout save), loosening, and "nobody could log in before either" (including an empty account list) are never refused.

### `key_lockout_reason`

The same guard for key edits: why writing `new_keys` as `user`'s authorized_keys file `path` is refused without `force`. Deleting the last login key, or saving an emptied file, while password login was off did exactly that; `config_set` had the check but the key edits that reach the same state did not. It reads the live policy (`password_auth || kbd_interactive`, root login), `/etc/passwd` and `/etc/shadow`, and for the edited user computes "has a key after" from `new_keys` plus that user's OTHER authorized-keys files (every file except `path`). It returns `None` (allows the edit) when `sshd -T` cannot be read, or when the best way in is no worse than before (`best_way`). The message names the user, says whether others lack "a key or a password" or "a key, and password login is off", and suggests adding another key (or turning password login on), plus "The panel terminal would still work." Callers: `update_public_key`, `put_authorized_keys_file`, `remove`.

`user_removal_lockout_reason` asks the same for deleting a Linux user: without this account, can anybody still log in?

### `key_way`, `login_key`, `allowed_by_rules`

`key_way` rates an authorized_keys text: a line counts when it opens a shell and `ssh-keygen` can fingerprint it. `login_key` takes the best of several files; one that exists and cannot be read is a `Maybe`. `allowed_by_rules` reads the user and group rules with sshd's `*` and `?` patterns.

### `parse_login_accounts`

Accounts in `/etc/passwd` with a login shell, as `(name, uid, home, has a password)`. Shells ending in `nologin` or `false` are skipped, as are lines with fewer than 7 fields, empty names and `#` lines. A password is usable when its `/etc/shadow` field is a hash: not empty, and not locked with `!` or `*`. Test `login_accounts_from_passwd_and_shadow` pins: `daemon` (nologin) and `ghost` (`/bin/false`) are out; `postgres` (`!`) and `apps` (`!*`, home `/srv/apps`) are in without a password; root and a `/bin/zsh` user have one; a broken line is skipped; with no shadow (not readable) nobody counts as having a password.

### `authorized_keys_files`

The files sshd reads an account's keys from: the `AuthorizedKeysFile` patterns with `%h`, `%u` and `%%` filled in (`%%` becomes a literal `%`), relative ones joined under the home. An empty pattern list means sshd's default `.ssh/authorized_keys` and `.ssh/authorized_keys2`; `none` is dropped. Test `authorized_keys_files_follow_the_sshd_setting` pins the default pair, `%h/.ssh/keys`, `/etc/ssh/keys/%u` to `/etc/ssh/keys/adrian`, `%%u` to `<home>/%u`, `none` to nothing, and that `parse_effective` splits a two-file `authorizedkeysfile` value.

### `line_opens_a_shell`

Whether an authorized_keys line can open a shell: a key line whose options, if it has any, do not force a command. Cloud images give root a key with `command="echo 'Please login as the user ...'"`, which must not count. Blank and `#` lines are false; a line starting with a key type (`ssh-`, `ecdsa-`, `sk-`) has no options and is true. Otherwise the options end at the first blank outside double quotes (backslash escapes honoured), and the line is false with a `command=` or `cert-authority` option or a passed `expiry-time` (case-insensitive). `split_key_line` splits a line into its options and the key. Test `a_key_with_a_forced_command_does_not_open_a_shell` pins: `from="10.0.0.0/8, 192.168.1.1"` (blank inside quotes) and `no-port-forwarding,no-pty` keys open a shell; `command="x"` in the trailing comment does not matter (a comment may say anything); the cloud-image `command="echo 'Please login as the user \"ubuntu\"';exit 142"` and `Command="/bin/backup"` do not open a shell; a commented key and whitespace do not.

### `has_login_key`

Any of the given files has a line that opens a shell and fingerprints. Files are read as bytes and decoded lossily: one byte outside UTF-8 in a comment does not hide the keys. Missing files are skipped. Test `only_a_key_that_opens_a_shell_counts_as_a_way_in` pins that a commented key, garbage and a `command=` key do not count, and that a Latin-1 byte in a comment does not hide a later `no-pty` key.

### `login_accounts`

Builds `LoginAccount`s from `parse_login_accounts` plus `login_key` over each account's `authorized_keys_files`. Used by `config_set`.

### `session_timeout_minutes` / `parse_sshd_time`

`session_timeout_minutes`: minutes from a `channeltimeout` value such as `session=30m`; the first entry of kind `session` or `*` wins, seconds round UP to minutes; 0 when no timeout covers interactive sessions. `parse_sshd_time` parses sshd's TIME FORMAT: `90`, `30m`, `1h30m` (units `s`, `m`, `h`, `d`, `w`; a bare number = seconds); anything else (e.g. `none`) is `None`. Test `channel_timeout_forms` pins: `agent-connection=1m session=1h30m` = 90, `*=90` (90 s) = 2, `global=5m` = 0, `1w` = 604800 s, `none` = `None`.

### `set_directive`

Set `name` to `value` in the panel drop-in as one line (key matched case-insensitively), replacing the first earlier one in place and dropping later duplicates, appending when absent; `None` drops every occurrence. Test `set_directive_replaces_appends_and_removes`.

### `comment_out_directive`

Comment out every active `name` line in sshd_config, appending `# moved to /etc/ssh/sshd_config.d/00-vps-panel.conf by vps-panel`. Needed because sshd listens on EVERY `Port` it reads, so a leftover line would keep the old port open next to the new one. Already-commented lines and other keys (`Portless`) are untouched (test `comment_out_leaves_comments_and_other_keys`).

### `SshdSnapshot` / `restore_sshd_files`

What the config files held before a save, to put back on failure. `dropin` = old drop-in body (`None` = there was none, so restore deletes it). `main` is only set when the save rewrote sshd_config. Restore writes with mode `0o644` and ignores errors.

### `listeners_on` / `port_is_taken` / `wait_for_listen`

`listeners_on` lists the listening sockets on a port with `ss`. `port_is_taken` tries to listen on the port itself, IPv4 and IPv6: open sessions on it (someone still logged in after an earlier port change) do not stop sshd from listening there, another program does. `wait_for_listen` polls `listeners_on` 20 times at 500 ms (10 s total) until sshd answers on every address family it answered on before (`families`: IPv4, IPv6).

### `apply_sshd`

Makes the running sshd use the files on disk. With socket activation (Ubuntu 24.04's default) systemd owns the listening socket: a reload re-reads the settings but keeps the old port, so a port change on a socket-activated system runs `systemctl daemon-reload` (which regenerates the socket from the config) then `systemctl restart ssh.socket`. Otherwise it runs `systemctl try-reload-or-restart ssh`, falling back to unit `sshd`; that is a no-op while a socket-activated `ssh.service` has not started yet, and it reads the new files when it does. Open sessions survive both paths (`ssh.service` runs with `KillMode=process`).

### `set_jail_port`

Keeps fail2ban's sshd jail banning on the real port. Skipped when `/etc/fail2ban/jail.d` does not exist. Port 22 removes `SSHD_JAIL_PORT_PATH`; any other port writes `[sshd]\nport = <port>` (mode `0o644`, with a "Managed by vps-panel" header). On success runs `fail2ban-client reload sshd` (errors ignored).

### `config_set`

Validation: at least one field; `port` 1..=65535 (0 refused); `idle_timeout_minutes` 0..=1440; `permit_root_login` one of `ROOT_LOGIN_MODES`. A process-wide `tokio::sync::Mutex` (static `OnceLock`) serialises saves.

Order of operations:
1. Read the effective config. Unless `force`, build before/after `LoginPolicy` and, when they differ, refuse with `lockout_reason` (Conflict).
2. A new port (different from the current first port) that something else listens on (`port_is_taken`) is refused with Conflict "already in use by another service".
3. Build the drop-in from the old one (or `DROPIN_HEADER`). Idle timeout writes `ChannelTimeout session=<m>m` and `UnusedConnectionTimeout <m>m` (both removed at 0). `ChannelTimeout` is used because it closes a session with no traffic; the old `ClientAliveInterval` + `ClientAliveCountMax 0` pair never did (on OpenSSH 8.2+ a zero count disables the disconnect). Password auth writes BOTH `PasswordAuthentication` and `KbdInteractiveAuthentication` to the same yes/no, because keyboard-interactive (PAM) is a second way to type a password.
4. On a port change, comment out `Port` in sshd_config (snapshotting it only when that changed the file).
5. Write the drop-in (dir `0o755`, file `0o644`), then sshd_config; a failed sshd_config write restores both.
6. `sshd -t`; on rejection restore and answer "sshd rejected the new settings, nothing was changed".
7. Prove sshd will use what was written BEFORE touching the live daemon: re-run `sshd -T` and compare each requested value (port list must be exactly `[new]`; password must have both password and kbd-interactive equal). Any mismatch restores the files and answers which settings "sshd would not use", that another sshd config file overrides the drop-in, and to check that sshd_config starts with `Include /etc/ssh/sshd_config.d/*.conf`.
8. Without a port change: `apply_sshd(false, ...)`; a failure restores the files ("sshd did not reload, the previous settings were restored").
9. With a port change: copy the firewall rules of the old port to the new one (`firewall::SshPortRules::open_new`; a refusal restores the files) BEFORE sshd moves to it, apply, and wait for sshd to listen; close the old port only once sshd is listening on the new one, so a failed switch can never leave SSH unreachable. On failure: restore files, start sshd again (`start_sshd_again`), take the new rules back, and say whether SSH answers on the old port again; when it does not, the message gives the command for the panel terminal. On success: remove the rules that were only for the old port (`close_old`), then `set_jail_port`.

### Key list types and `list`

- `UserQuery { user }`, `AddKey { user, key, label? }`.
- `KeyRow`: `fingerprint`, `key_type`, `comment`, `keypair_name`, `authorized`, `opens_shell` (`line_opens_a_shell` of a line `ssh-keygen` can read; the setup wizard counts only these). `keypair_name`: when the row corresponds to a keypair the panel generated (via `generate_keypair`), the filename under `~/.ssh/` where the private half lives. It lets the UI offer a "View private key" action only when there is actually a private key on disk for the row, versus paste-imported keys where only the public half exists. `authorized`: false for a keypair in `~/.ssh/` whose public half is not in `authorized_keys`: the server can use it to reach other hosts (a deploy key for git over SSH, say) but it does not log in here. Such keypairs are listed so one put there by hand shows up too; nothing adds it to `authorized_keys`.
- `list` resolves `authorized_keys_path` and `ssh_home_dir_lookup` and returns `list_rows`.

### `list_rows`

The `authorized_keys` lines in file order, then the keypairs in `ssh_dir` that are not among them (`authorized: false`), sorted by name. It first indexes every `<name>.pub` in `~/.ssh/` by fingerprint (only when the private `<name>` is also on disk) so an authorized_keys entry matches back to its keypair regardless of its comment, which the operator may have changed or which may have been imported without the panel's marker. A line `ssh-keygen` cannot fingerprint gets the synthetic fingerprint `line-<N>` (1-based line number, comments counted), type `unknown` and a comment naming the line. Type and comment are read past a line's options (`key_type_and_comment`). Only keypairs whose name passes `is_keypair_name` are appended, the names the private-key and purge endpoints accept, so every action on the row works. Test `lists_login_keys_then_keypairs_that_do_not_log_in` pins: a generated login key row carries its `keypair_name`; a pasted key (only the public half is on the server) has none; a keypair put in `~/.ssh` by hand and never added to authorized_keys is listed last with `authorized: false` and its key type; a name like `Bad.Name` (not accepted by those endpoints) and an orphan `.pub` without its private half are not listed.

### `scan_pub_files`

Scans `ssh_dir` for `<name>.pub` files whose matching private file `<name>` also exists and returns `fingerprint -> name`. Requiring the private file stops orphan `.pub` files from showing up as actionable keypairs in the UI.

### `get_public_key` / `public_key_line`

`get_public_key` returns the public-key line for a fingerprint, so the UI can show and copy the same `ssh-ed25519 AAAA...` text the operator would otherwise have to SSH in and `cat ~/.ssh/...pub` for; `NotFound` when absent. `public_key_line`: the matching `authorized_keys` line, or else the `<name>.pub` of a keypair that is not a login key (`KeyRow::authorized` false). Test `lists_login_keys_then_keypairs_that_do_not_log_in` also pins this (the "View keypair" case): a login key's public half comes from authorized_keys, the other keypair's from its `.pub`, and an unknown fingerprint gives `None`.

### `get_private_key`

Returns the private-key file content for a panel-generated keypair. Refuses any name that `is_keypair_name` rejects (the same validator the create flow uses), so this endpoint cannot be turned into a generic "read any file under `~/.ssh/`" sink. Missing file = `NotFound`.

### `UpdateKeyBody` / `UpdateKeyResp`

`seen` (every read of a file for editing returns it, every save may send it back): a mark of the content the editor opened. When the file has changed since, the save is refused (`refuse_changed_file`) and nothing overrides that, `force` included; a save without `seen` works as before. `UpdateKeyBody.force` (default false): authorized_keys writes only; write it even though nobody could log in over SSH afterwards (`key_lockout_reason`). `UpdateKeyResp.fingerprint`: the new fingerprint of the saved key, recomputed from the saved content, so the UI can re-bind its "current fingerprint" and the next read uses the new value instead of 404ing against the old one (`None` for whole-file and private-key writes).

### `update_public_key`

Replaces the `authorized_keys` line matching `fp` with `body.content`. Validates the content has at least `<type> <base64>`, is a single line (it replaces one line, so it has to be one) and is a parseable key, then rewrites the file atomically (dir `0o700`, file `0o600`, chowned to the user). If the content changes the underlying key (not just the comment), the row's fingerprint moves with it. Editing a line into a key another line already holds is refused (Conflict "this key is already authorised for `<user>`"): it made the same duplicate `add` refuses, two rows with one fingerprint that were deleted together. Unless `force`, `key_lockout_reason` runs on the new body.

When the OLD fingerprint also matches a `~/.ssh/<name>.pub` (the row was a panel-managed keypair), that `.pub` is rewritten with the same new content (mode `0o644`). Otherwise the next `list` would lose the row's `keypair_name`, because `scan_pub_files` matches by fingerprint and a stale `.pub` no longer matches the new line. The directory is scanned with the OLD fingerprint because that is what is still on disk until the file is touched. This sync is best-effort: a failure does not roll back the authorized_keys write (which already succeeded) but is logged with `tracing::warn!` (target `ssh.update_public_key`) so the operator can see the divergence.

### Raw whole-file editing: `SshFileQuery`, `ssh_config_path`, `get_authorized_keys_file`, `put_authorized_keys_file`, `get_ssh_config_file`, `put_ssh_config_file`

The `/ssh/keys` CRUD works line by line; this surface gives the operator the full file body for `authorized_keys` and `~/.ssh/config`, so they can hand-tweak what the structured API does not model (e.g. `from="..."` options on a key, arbitrary Host blocks in config). Same auth (panel session), and the path is restricted to those two well-known files. Both writes use dir `0o700`, file `0o600` and chown to the user. `put_authorized_keys_file` always ends the body with a newline and runs `key_lockout_reason` unless `force`; `put_ssh_config_file` adds the newline only to a non-empty body and has no lockout check.

### `update_private_key`

Overwrites the private-key file at `~/<user_home>/.ssh/<name>` (the user's `~/.ssh` as `ssh_home_dir_lookup` resolves it from `/etc/passwd`) with `body.content` (trimmed, newline-terminated, mode `0o600`, chowned). `name` is validated with the same allowlist as `generate_keypair` and `get_private_key` so the endpoint cannot write to arbitrary paths, and the content must start with `-----BEGIN` (a PEM/OpenSSH block). The `.pub` next to it is written again when it belongs to another key (`matching_public_key`), with its old comment; for a key with a passphrase it stays as it is.

### `authorized_line` / `add`

`authorized_line` builds the ONE `authorized_keys` line for a pasted key and its optional label (`<key> <label>`). A line break inside either is refused: it added a second line, so a label could carry in another key that nobody asked to add. Test `an_added_key_is_exactly_one_line` pins trimming, the label join, refusal of `\n` or `\r` in the key or the label, and refusal of a key with no base64 part.

`add` and `generate_keypair` refuse when sshd reads this user's keys from another file than the one the panel writes (`refuse_unread_key_file`); the message names the file. `add` refuses an invalid key and refuses a key already in the file (Conflict "this key is already authorised for `<user>`"): a second line with the same key made a second row with the same fingerprint, and deleting either row removed both. Then it appends (dir `0o700`, file `0o600`, chown).

### `has_key_with_fingerprint`

Whether any line of an authorized_keys body holds the key with fingerprint `fp`, whatever its comment or options. Test `a_key_already_in_the_file_is_found_whatever_its_comment` pins a key behind a `from="10.0.0.0/8"` option found through a re-labelled paste, a different key not found, and an empty body.

### `GenerateKeypair` / `GenerateKeypairResp` / `KEYPAIR_NAME_RE`

`GenerateKeypair.name`: the keypair's filename inside `~/.ssh/`, which also becomes the Host alias in `~/.ssh/config`; it must be lowercase alphanumeric with `_` / `-` so it is safe as both a filename and an SSH Host token. `KEYPAIR_NAME_RE` = `^[a-z0-9][a-z0-9_-]{0,30}[a-z0-9]$` (2 to 32 characters). `GenerateKeypairResp.public_key`: the full content of `<name>.pub` so the UI can show and copy it (the operator typically pastes it into GitHub's Deploy Keys); also returns both paths.

### `generate_keypair`

1. Validates the user (`is_safe_user`), the name regex, and `is_keypair_name` (refuses names `~/.ssh` already uses: "is a file ~/.ssh already uses; pick another keypair name").
2. Refuses (Conflict) when either `<name>` or `<name>.pub` exists, checked with `symlink_metadata`, not `exists()`: a dangling symlink the user left at either name reads as "not there" to `exists()`, and `ssh-keygen` (running as root) then wrote the key through it to wherever it pointed.
3. Ensures `~/.ssh/` with `0o700`, chowned to the target user.
4. `ssh-keygen -t ed25519 -f <path> -N "" -C <name>@<user> -q`, in a temporary folder only root can enter; the two files are then written into `~/.ssh` with `fs_atomic`. ed25519 is the modern default; no passphrase so the server can use the key non-interactively (typical for git over SSH from CI or cron). The comment `<name>@<user>` (e.g. `github_vps_panel@apps`) makes the public-key line self-describing (which keypair, on which account). The ssh-keygen default `root@<hostname>` is deliberately avoided: the agent always runs as root, and that comment would leak the panel hostname into every public key the operator pastes into GitHub or hands to a teammate. `<name>@<user>` carries the same amount of useful information (which key, where it lives) without the leak.
5. ssh-keygen already creates `0600`/`0644`; the modes are reaffirmed and both files chowned to the target user.
6. Appends the public half to `authorized_keys` (`append_unique_line`, mode `0o600`, chown) so the same keypair can also be used to SSH back into this account.
7. Appends a Host block to `~/.ssh/config` (`0o600`, chown): `Host <name>` / `HostName github.com` / `User git` / `IdentityFile ~/.ssh/<name>` / `IdentitiesOnly yes`, preceded by a blank line. Idempotent: an existing Host block with the same alias means no second block is written (the source comment noted a second block "would otherwise let ssh pick the last one which is what the operator wants, but messy").

### `chown_for_user_dir`, `append_unique_line`, `append_unique_host_block`

`chown_for_user_dir` chowns a directory to the user (no-op on non-unix). `append_unique_line` appends a line unless an identical (trimmed) line exists, mode `0o600`. `append_unique_host_block` does a cheap duplicate check: any line that is `Host <alias>`, or starts with `Host <alias>` followed by a space or tab (extra hosts on the same line), means the block is not written.

### `strip_host_block`

Removes every `Host <alias>` block in the exact single-alias form `generate_keypair` writes. A block runs from its `Host` line up to (excluding) the next `Host` or `Match` line or EOF; the keyword matches case-insensitively. Multi-alias lines (`Host a b`) are left alone: removing them would take other aliases' config with them. One blank separator line immediately before the block is dropped too (generate writes one). A body left with only whitespace becomes empty. Returns the new body and whether anything was removed. Tests pin: leading block (`strips_leading_block`), trailing block plus its blank separator (`strips_trailing_block_and_blank_separator`), no-op for an absent alias (`noop_when_alias_absent`), multi-alias lines untouched (`leaves_multi_alias_host_lines_alone`), lowercase `host` matched (`matches_host_keyword_case_insensitively`), a whole-file block leaves `""` (`whole_file_block_leaves_empty_body`), a block ends at `Match` (`block_ends_at_match_keyword`), empty input is a no-op (`empty_config_is_noop`). `TWO_BLOCKS` in the tests is two blocks exactly as `generate_keypair` writes them (a blank separator before each appended block).

### `RemoveKeyQuery` / `remove`

`purge_keypair`: when set, also delete the panel-generated keypair files `~/.ssh/<name>` and `~/.ssh/<name>.pub` and strip the `Host <name>` block from `~/.ssh/config`. Without it, removing a generated key's authorized_keys line left the files behind, invisible in the UI (the list was driven by authorized_keys lines) but still blocking `generate_keypair` from reusing the name. `force`: remove even though nobody could log in over SSH afterwards.

`remove` resolves and verifies the purge target BEFORE mutating anything, so a bad request (malformed name, fingerprint mismatch) fails clean with the system untouched. The files must belong to the key being removed: an on-disk `.pub` must fingerprint-match `fp` (the UI derives `keypair_name` from exactly that match), else Invalid "keypair '`<name>`' does not match this key's fingerprint; nothing was deleted". A missing `.pub` is allowed through: that is the half-purged recovery case, and deleting the leftovers is the point of the flag. Then, if a line would be removed and not `force`, `key_lockout_reason` runs on the new body; `drop_authorized_line` removes it (chown only when written); finally the purge deletes both files and strips the Host block (rewriting config only when it changed).

### `drop_authorized_line` / `without_line`

`drop_authorized_line` drops the line whose fingerprint is `fp` and returns whether one went. The file is written only then: a keypair that is not a login key has no line (purging its files is the whole delete), and writing anyway would create the file for an account that never had one. `without_line` matches a line by fingerprint, or, for a line ssh-keygen cannot read, by the list's `line-<N>` id: deleting such a row used to answer ok and remove nothing. Tests: `drops_a_line_ssh_keygen_cannot_read_by_its_list_id` (line 1 is a comment, which the list never shows, so `line-1` removes nothing; `line-2` removes the garbage line); `drops_only_a_matching_line_and_writes_only_then` (a second drop of the same fingerprint changes nothing; with no authorized_keys at all, deleting a keypair must not create one).

### `authorized_keys_path` / `ssh_home_dir_lookup`

`ssh_home_dir_lookup` resolves the user's `~/.ssh` through `/etc/passwd` (`nix::unistd::User::from_name`) instead of hardcoding `/root/.ssh` or `/home/<user>/.ssh`. That matters for system users such as `apps` whose home is not `/home/apps`: without it the SSH-key handlers would write to a path sshd never checks. The user name is validated first (`is_safe_user`). The non-unix branch (`/root/.ssh` or `/home/<user>/.ssh`) is a dev-only fallback; the agent only ships on Linux.

### `read_user_file`, `read_text`, `read_key_text`

Files under a user's `~/.ssh`, read through `fs_atomic::read_user_file`, which follows no link the user made: the file is written back as the user's own. `read_text` is strict: a file that is not plain text is an error, so rewriting it never drops keys. `read_key_text` decodes lossily, for lists and the lockout check. `read_user_file` is `read_text` with a missing file read as empty. Test `a_file_that_cannot_be_read_is_not_taken_for_an_empty_one`.

### `lock_key_files`

One change to key files at a time, for every write in this file and for the key step of a server transfer.

### `is_keypair_name`

A name a keypair may have: matches `KEYPAIR_NAME_RE` and is not one of the files `~/.ssh` already uses: `authorized_keys`, `authorized_keys2`, `config`, `known_hosts`, `environment`, `rc`. A keypair called `config` put its private key in the user's ssh config, and deleting it removed that file. Test `keypair_names_leave_the_files_ssh_uses_alone` (also rejects `a`, `Bad.Name`, `../x`).

### `is_safe_user`, `chown_for_user`, `fingerprint`

`is_safe_user`: `^[a-z_][a-z0-9_-]{0,31}$`. `chown_for_user` chowns the file and (best-effort) its parent directory to the user; no-op on non-unix. `fingerprint` runs `ssh-keygen -lf /dev/stdin` with the line on stdin and returns the second field (`SHA256:...`).

### Test helpers

`scratch_ssh_dir` creates a scratch `~/.ssh` (a fresh `ssh-keys-<uuid>` directory in the temp dir); the `keygen(dir, name, comment)` helper fills it with real keys (`ssh-keygen -q -t ed25519 -N "" -C <comment> -f <dir>/<name>`, returning the trimmed `.pub` line). Real keys are used because `ssh-keygen` also computes the fingerprints the code under test matches on. In `lists_login_keys_then_keypairs_that_do_not_log_in` the fixtures are: `pasted` (only the public half of a key added by paste is on the server), `github_vps_panel` (put in `~/.ssh` by hand, never added to authorized_keys), `Bad.Name` (not a name the private-key and purge endpoints accept) and `orphan` (a `.pub` without its private half is not a keypair).

## `agent/src/handlers/ssl.rs`

TLS certificates: listing every certificate on disk, ordering and renewing Let's Encrypt (ACME HTTP-01, through `instant-acme`) certificates into `/etc/vps-panel/certs/<primary>/`, the daily renewal loop, and wiring certificates into Postfix and Dovecot (the panel-host fallback cert plus per-tenant `mail.<domain>` SNI maps).

### `IssueReq`

`{ domain }`, the body of `/ssl/issue` and `/ssl/renew`.

### `CertRow`

`domain`, `not_after`, `days_remaining`, `serving`. `serving` is false when nothing uses the cert any more: no nginx vhost serves this name (site deleted, cert kept on purpose) AND it covers no live mail tenant's `mail.<d>`. The renewal loop skips these (there is nothing to answer the HTTP-01 challenge and nothing presents the cert) and the dashboard does not count them as "expiring". A mail-only cert stays `true` so it can never expire unnoticed.

### `resolve_acme_email`

The ACME contact email: the panel.db `settings` row `panel.acme_email` when non-blank (trimmed), else `Config::acme_email`.

### `list` / `read_certs_dir`

Enumerates BOTH the panel's own cert dir `/etc/vps-panel/certs` and certbot's `/etc/letsencrypt/live`, so the dashboard count and any "list all certs" view match what is actually serving traffic. `existing_cert_paths()` (`sites.rs`) and `mail_cert_pair_for()` (this file) both fall back to `/etc/letsencrypt/live/` when picking a cert for a vhost or mail SNI; without the merge the dashboard understated reality. Rows are deduplicated by domain: when both dirs have a cert for the same name, the panel-managed one wins (the panel dir is read first), matching the precedence in `existing_cert_paths`. Only subdirectories holding a `fullchain.pem` count. `serving` = `has_serving_vhost` or a non-empty `mail_tenants_covered`. Rows are sorted by domain.

### `issue` / `renew` / `spawn_issue_task`

`spawn_issue_task` is the body of `/ssl/issue` (task kind `ssl.issue:<domain>`) and `/ssl/renew` (`ssl.renew:<domain>`; the Domains page Renew button and MCP `ssl.renew`): order the cert, then make every consumer pick it up. The domain is trimmed, a trailing `.` removed, lowercased and checked with `validate::is_safe_subdomain`. The task:
1. Resolves the ACME email and the SAN list (`desired_san_set`).
2. Decides renewal vs first certificate by whether `/etc/vps-panel/certs/<domain>/fullchain.pem` exists. With a certificate on disk it is a renewal and goes on when DNS is not ready for one of the OTHER names (see `renew_for_names`), logging "renewing all the same: a name that cannot be validated is left out of the certificate". A first certificate is not ordered until every name it was asked for is ready. A preflight failure on the primary always stops it. A stop logs the failures through `log_preflight_failures` and fails the task.
3. Orders through `renew_for_names` (renewal) or `issue_for_names` (first).
4. On success regenerates the mail SNI maps (a failure is only a logged warning) and runs `reload_nginx_checked`. nginx keeps serving the old cert from memory until it reloads, so a task that wrote the new files but could not reload nginx is reported as FAILED ("certificate saved, but ..."); success logs "nginx reloaded; the new certificate is live".

### `reload_nginx_checked`

`pub(crate)`. `nginx -t` (`handlers::nginx::test_config`), then `systemctl reload nginx`. nginx reads certificate files only at (re)load, so every path that writes a cert a vhost uses must end here. Returns the reason when the config does not test clean ("nginx -t failed, so nginx was not reloaded: ..."); nothing is reloaded then.

While a reload is owed, `/etc/vps-panel/nginx-reload-due` exists: it is written before the reload and removed after it. The daily run tries again when it is there (`reload_nginx_if_due`), so a certificate saved while nginx had a broken configuration is still loaded later.

### `ensure_mail_acme_helpers`

`pub(crate)`. A cert that lists `mail.<tenant>` is validated over HTTP-01 through the tenant's port-80 helper vhost. That vhost can be missing (removed by hand, or a tenant older than the helper), which would fail the whole order, including the site names it shares a cert with. So for every `mail.` name whose tenant is a live mail domain it reinstalls the helper first (`handlers::mail::ensure_mail_http_vhost`); a failure is logged to the task, not fatal.

### `run_acme_preflight` / `acme_preflight_failures` / `preflight_lines` / `log_preflight_failures`

`run_acme_preflight` preflights every SAN before ACME so a stale or missing DNS record fails fast instead of timing out inside `instant-acme`; returns false to abort. `acme_preflight_failures` is the preflight itself: runs `ensure_mail_acme_helpers`, then `handlers::dns::preflight_acme_dns` per name, logging and collecting `(name, reason)` for every name whose DNS is not ready. `preflight_lines` formats them as `name: reason`. `log_preflight_failures` (`pub(crate)`): the panel shows a failed task's LAST log line as the reason, and the checks log per name, so when an earlier name failed and a later one passed the last line was the later name's "points at this server". It therefore says what failed once more at the end: "no certificate was ordered, DNS is not ready: a | b".

### `issue_for` / `issue_for_names`

`issue_for` is `issue_for_names` for a single name. `issue_for_names` runs `order_and_install` and converts `OrderError` to `AgentError`.

### `OrderError`

Why an order produced no certificate. `Invalid { unvalidated, detail }`: the ACME server could not validate every name; `unvalidated` are the names whose authorization was not valid when the order failed. `Other(AgentError)` for everything else. Converting `Invalid` to `AgentError` gives `order invalid: <detail>`.

### `renew_for_names`

`pub(crate)`. A renewal. It used to be all names or nothing: with "Force www" on and no DNS record for `www.<domain>`, every renewal failed on that one name and the certificate of the site itself ran out. Now, when the ACME server cannot validate a name whose public DNS does not point at this server, the order is tried ONCE more without it. The primary name always stays. Returns the names the new certificate lists. Only for a certificate being renewed: a first order for names the operator asked for fails as a whole, so the reason is seen.

Steps after an `OrderError::Invalid`:
- Only names the ACME server did NOT validate are suspects (`renewal_suspects`); a name it did validate reaches this server, whatever the DNS check here makes of it (a name behind a proxy).
- Each suspect is checked with `handlers::dns::verify_public_dns`; those that fail are left out.
- If none is left out (`renewal_retry_names` is `None`), every name points here, so the same order would fail the same way: the original error is returned.
- The DNS check must work on this server before a name is dropped on its word: without `dig`, or behind a proxy or NAT, it finds no name here. So the primary itself must pass `verify_public_dns`; otherwise it logs "not ordering again without ...: the DNS check does not find `<primary>` here either" and fails.
- Each dropped name is logged to the task and `tracing::warn!` ("renewal: name left out of the certificate"), then it orders again for the kept names and logs "renewed without ... Renew the certificate again once DNS for that name / those names points at this server".

### `renewal_suspects` / `renewal_retry_names`

`renewal_suspects`: the names of a failed renewal that may be left out of the second order: the ones the ACME server did not validate (case-insensitive), never the primary. `renewal_retry_names`: the names for the second order, all but `left_out` and the primary in any case; `None` when nothing is left out. Test `a_failed_renewal_is_retried_without_the_names_that_do_not_point_here` (scenario: Force www with no DNS record for www; the renewal is retried for the site's own name and what else validated) pins: when the ACME server refused only www, mail (validated) is not asked about and the retry is `example.com, mail.example.com`; the primary is never a candidate even when it is what failed (an `EXAMPLE.com` unvalidated entry is ignored, and a `left_out` containing the primary keeps it); an empty `left_out` gives `None` (every unvalidated name points here: nothing to leave out, no retry) and an empty unvalidated list gives no suspects; a certificate for one name has nothing to fall back to.

### `order_and_install`

Orders a certificate for `names` and installs it as `primary`'s:
- Refuses an empty name list and an invalid ACME email (`validate::validate_acme_email`, logged to the task).
- Takes `cert_order_lock(primary)`: orders for the same primary never overlap, because they would write the same cert/key pair and could leave a key that does not match its cert.
- Runs `order_certificate` under `ORDER_TIMEOUT`; on expiry fails with "the ACME server did not complete the order within 5 minutes".
- Writes `/etc/vps-panel/certs/<primary>/fullchain.pem` then `privkey.pem` (dir `0o750`, files `0o640`). The pair goes in together or not at all: a new cert next to the old key fails `nginx -t`, and with it every later site change. So when the key write fails, the previous cert is written back, or the new cert removed when there was none.
- When `Config::vps_panel_gid` is non-zero, both files are chowned `root:<vps_panel_gid>` (errors ignored).
- When `primary` equals the LIVE panel host (`live_panel_host`, because after a hostname change `cfg` still has the old one until the agent restarts), it rewires Postfix and Dovecot to the new cert through `apply_mail_cert` (a failure is only logged: "mail tls update failed").

### `ORDER_TIMEOUT`

`Duration::from_secs(300)`, the longest one order may take. `instant-acme` sets no timeout on its requests and the certificate poll had no limit, so a stalled connection kept the task running for good: it held the lock for its name (no later order or renewal could run), and a running task blocks panel updates.

### `order_certificate`

The ACME part of an order: account, HTTP-01 challenges, finalize. Returns the certificate chain and its private key as PEM; nothing is installed.
- Account: `load_acme_account` reuses the saved account for this directory and email ("using the saved ACME account at ..."); otherwise `Account::create` with contact `mailto:<email>`, terms of service agreed, and the credentials are saved.
- Authorizations already `Valid` are skipped; anything but `Pending`/`Valid` fails ("unexpected authorization status"); an authorization without an HTTP-01 challenge fails ("no http-01 challenge offered").
- Each challenge token is written to `<nginx_template::ACME_WEBROOT>/.well-known/acme-challenge/<token>` (dir `0o755`, file `0o644`) with the key authorization, then marked ready.
- Polls the order with a growing pause (2, 4, 8, then every 10 s) for up to `POLL_LIMIT` (180 s). It used to stop after 60 s, which is shorter than Let's Encrypt keeps an authorization pending while its validators wait out a connection to port 80 that is dropped (firewall, or an A/AAAA record that points elsewhere), so such a name failed with a bare "order did not become ready in time" and never showed the CA's own verdict. On `Invalid` it fetches the authorizations to build `detail` (`format_invalid_order`) and `unvalidated` (`unvalidated_names`); if they cannot be fetched, every name counts as unvalidated. Still pending at `POLL_LIMIT`: it fetches the authorizations, logs "order still pending: ..." and fails with "order did not become ready within 180 s: <`format_stuck_order`>".
- The challenge files are held in a `TokenFiles` guard that deletes them when it is dropped: after every name is validated, and on every failure path too (they used to stay in the webroot whenever an order failed).
- Generates a fresh key pair and a CSR with `rcgen` (empty distinguished name, the names as SANs), finalizes, then polls `certificate()` every 2 s until it is issued (bounded only by `ORDER_TIMEOUT`).

### `live_panel_host`

`PANEL_HOST` as it is in `.env` now (`handlers::system::current_panel_host`), else the value the agent started with (`Config::panel_host`, lowercased).

### `ACME_ACCOUNT_FILE` / `SavedAcmeAccount` / `load_acme_account` / `save_acme_account`

`ACME_ACCOUNT_FILE` = `/etc/vps-panel/acme-account.json`, saved ACME account credentials, a root-only file (mode `0o600`). Every order used to register a brand-new account, and Let's Encrypt allows only 10 new accounts per IP per 3 hours: a day with many renewals, or a few agent restarts, hit that limit. `SavedAcmeAccount` holds `directory`, `email`, `credentials`. `load_acme_account` returns the saved account only if it was made for this directory AND contact email and still loads (a load failure is a `tracing::warn!` and a new account is created); anything else means a new account. Saving failures are only logged.

### `cert_order_lock`

One async lock per cert primary name, shared by every issuing path (a static `HashMap` of `Arc<tokio::sync::Mutex<()>>`).

### `POLL_LIMIT` / `TokenFiles` / `format_stuck_order`

`POLL_LIMIT`: 180 s, how long `order_certificate` waits for the order to leave `Pending`; it stays inside `ORDER_TIMEOUT`. `TokenFiles`: the challenge files of one order, removed on drop. Test `token_files_are_removed_on_drop`. `format_stuck_order`: for each non-valid authorization, `<name> http-01 <challenge status>` (lowercased) joined with `; `, followed by a hint that the CA was still trying port 80 and that the A/AAAA records and any firewall should be checked; "every name validated, waiting on the CA" when nothing is left. Tests `stuck_order_names_the_pending_challenge_and_port_80`, `stuck_order_with_every_name_valid_blames_the_ca`.

### `unvalidated_names` / `format_invalid_order`

`unvalidated_names`: the names of an order the ACME server has not validated, lowercased: failed, or not reached before the order failed on another name (any status other than `Valid`). Test `the_names_an_invalid_order_did_not_validate` pins that `Invalid` and `Pending` names count (lowercased) and a `Valid` one does not. `format_invalid_order` lists, per non-valid authorization, `name: <ChallengeType>=<error type> <detail>` for each challenge error, or `name status=<status>` when none, joined with ` | `; "(no challenge errors reported)" when empty.

### `apply_mail_cert`

`pub(crate)`. Wires a cert as the Postfix/Dovecot default (the fallback for clients that send no SNI): `postconf -e smtpd_tls_cert_file=...` and `smtpd_tls_key_file=...`, writes `/etc/dovecot/conf.d/98-vps-panel-tls.conf` with `ssl_cert = <...` / `ssl_key = <...` (mode `0o644`), then reloads postfix and dovecot. The `domain` argument is unused.

`is_default_mail_cert`: whether Postfix or Dovecot use the certificate of a name as this default. Such a certificate counts as in use and is renewed even when no site has the name, for example the hostname the panel had before. When its name no longer points here it cannot be renewed: `scan_and_renew` then warns through `notify::cert_expiry`.

### `cert_expiry`

`pub(crate)`. `openssl x509 -noout -enddate`; returns the raw `notAfter` text and whole days remaining. openssl emits e.g. `Jul 29 17:30:31 2026 GMT`. chrono's `%Z` parser is unreliable for timezone abbreviations, so the trailing token (`GMT`) is stripped and the remainder parsed with `%b %e %H:%M:%S %Y` as a chrono `NaiveDateTime` treated as UTC (GMT == UTC for X.509 notAfter purposes).

### `renewal_loop` / `scan_and_renew`

`renewal_loop` runs `scan_and_renew` at agent start and then every 86400 s (daily). `scan_and_renew` walks `/etc/vps-panel/certs` only (certbot's dir is renewed by certbot). For a cert with fewer than 30 days left:
- No serving vhost (`has_serving_vhost` false) and not the default mail certificate: no vhost answers HTTP-01 for this name any more. If the cert still covers a live tenant's `mail.<d>` (site deleted, mail kept; or a standalone `mail.<d>` cert whose helper vhost is gone), Postfix/Dovecot still present it, so `mail.<d>` gets a cert of its own through the helper vhost instead of mail TLS expiring: per tenant it runs `handlers::mail::ensure_mail_http_vhost` (failure: warn plus `notify::cert_cannot_start`), then `notify::cert_started`, then `spawn_mail_cert_task` (and `notify::cert_expiry` when a task started). Once that cert exists, `mail_cert_plan` reports `Covered` and this stops. If it covers no live tenant, nothing uses it (a site removed with its cert kept): ordering would fail every day forever and burn Let's Encrypt quota, so it is skipped with an info log "skipping renewal: nothing serves this cert (orphaned)"; deleting the directory under `/etc/vps-panel/certs` silences that log line.
- Serving: `notify::cert_expiry`, then skip when a live task of kind exactly `ssl.renew:<domain>` exists. The loop also runs at agent start, so a restart in the middle of a renewal must not stack a second order; the WHOLE kind is matched, not a prefix, because `example.com.au`'s task is not `example.com`'s. Otherwise a task `ssl.renew:<domain>` runs `ensure_mail_acme_helpers`, `renew_for_names`, regenerates mail SNI (warning only) and `reload_nginx_checked` (failure fails the task: "certificate renewed, but ...").
- With 30 days or more left it only calls `notify::cert_expiry`.

After the walk, `refresh_mail_sni_if_stale` runs (a failure is a warning). Certs renewed outside the panel (certbot's own timer) change on disk without anyone rebuilding the Postfix map, which embeds the PEM, or reloading Dovecot; this catches that, and any tenant whose best cert changed.

### `desired_san_set`

`pub(crate)`. The full SAN list a cert for `domain` should cover, given the panel's current state. Always includes the bare domain. Adds `www.<domain>` when the site has `force_www_redirect` set in panel.db `sites`, OR when the site's vhost still serves `www.<domain>` and the current cert carries it: the flag is in panel.db, and a site made through the MCP `sites.create` tool has no row there, so its cert lost www at the first renewal while nginx went on serving `https://www.<domain>` with it. Adds `mail.<domain>` when the domain is a mail tenant, so the same cert can serve SMTP/IMAP for that hostname through the Postfix/Dovecot SNI maps. When the mail database does not answer (MariaDB down or restarting), `mail.<domain>` is kept if the current cert carries it: a renewal at that moment used to drop it, and Postfix/Dovecot then had no cert for it until someone noticed.

### `site_vhost_serves` / `vhost_has_server_name`

`site_vhost_serves`: does the panel site for `domain` (`/etc/nginx/sites-enabled/site-<domain>`) have a server block for `name`? `vhost_has_server_name` looks for a line that is exactly `server_name <name>;` after trimming. Test `finds_the_www_block_of_a_site_vhost` pins that both blocks of a two-block vhost are found, `www.example.org.au` does not match, and a vhost with only the apex has no www.

### `has_mail_domain` / `mail_domain_lookup`

`mail_domain_lookup`: whether `domain` is a row of MariaDB `mail.virtual_domains`; `None` when the mail database could not be asked. `has_mail_domain` treats `None` as false.

### SNI file constants

- `POSTFIX_SNI_MAP` = `/etc/postfix/sni-map` (hashed to `sni-map.db` by `postmap`).
- `DOVECOT_SNI_CONF` = `/etc/dovecot/conf.d/99-vps-panel-sni.conf`. It must sort AFTER `98-vps-panel-tls.conf`: a global `ssl_cert` that follows a `local_name` filter makes `doveconf` warn on every run. The per-tenant blocks win either way; only the warning depends on the order.
- `LEGACY_DOVECOT_SNI_CONF` = `/etc/dovecot/conf.d/97-vps-panel-sni.conf`, where the Dovecot SNI file used to live. Removed on every regeneration so the old and new files never both define the same `local_name` blocks.

### `cert_san_names` / `parse_san_names` / `cert_covers`

`cert_san_names`: names in the certificate's subjectAltName extension, lowercased (`openssl x509 -noout -ext subjectAltName`; empty on any error). `parse_san_names` pulls the `DNS:` entries out of that output, splitting on commas and whitespace (test `parses_openssl_san_output`: two names, empty input, and `DNS:Mail.Example.COM` lowercased). `cert_covers`: does the cert list `name` (case-insensitive) as a SAN.

### `has_serving_vhost`

`pub(crate)`. Is there an nginx vhost in sites-enabled that serves `name`: a panel site (`site-<name>`), an app / ACME-helper / external vhost (`<name>`), or the panel host itself (`vps-panel.conf`, only when `name` is the panel host). Without one there is nothing to answer an HTTP-01 challenge and nothing that uses the cert. The panel host compared is the LIVE one (`live_panel_host`): with the one the agent started with, the cert of a hostname set since then counted as unused and was never renewed.

### `mail_tenants_covered`

`pub(crate)`. Live mail tenants whose `mail.<tenant>` host the cert lists. Postfix/Dovecot present such a cert, so it is in use even when no nginx vhost serves any of its names.

### `mail_cert_pair_for`

`pub(crate)`. The cert pair Postfix/Dovecot should present for `mail.<domain>`: of the candidates whose SAN list actually contains that hostname (and whose `fullchain.pem` and `privkey.pem` both exist), the one that expires LAST, so an expiring or expired site cert never shadows a fresh standalone one. Ties keep this order: panel `<d>` (site cert carrying the mail SAN), panel `mail.<d>` (standalone), then the certbot equivalents under `/etc/letsencrypt/live/`. An unreadable expiry counts as `i64::MIN`. A cert that does not list `mail.<d>` is never returned: presenting it would be a name mismatch.

### `MailCertPlan` / `mail_cert_plan`

- `Covered`: a valid cert with at least 30 days left already lists `mail.<d>`.
- `ReissueSite`: re-issue the tenant's own site cert (a panel-managed vhost, `site-<d>` or `<d>` in sites-enabled, and the panel cert dir both exist) so it gains the `mail.<d>` SAN. One cert for the site and its mail host, renewed together.
- `Standalone`: order a standalone cert for `mail.<d>`, validated through the ACME helper vhost `mail.rs::ensure_mail_http_vhost` installs.

### `spawn_mail_cert_task`

`pub(crate)`. Kicks off the task (kind `mail.ssl:<tenant>`) that gets `mail.<tenant>` a valid cert and wires it into Postfix/Dovecot. Returns `None` when nothing has to be ordered: the name is already covered (the SNI maps are regenerated anyway, so a cert that appeared out of band gets picked up) or an SSL task for this domain is already in flight. In-flight means a live task of exactly one of the kinds `sites.ssl:<t>`, `ssl.renew:<t>`, `ssl.issue:<t>`, `mail.ssl:<t>`: whole kinds, not prefixes, so a task for `example.com` running must not keep `example.co` (or `example.com.au`) from getting its mail cert. `ReissueSite` orders with primary = tenant and `desired_san_set` (plus `mail.<t>` if missing); `Standalone` orders primary = `mail.<t>` alone. The task runs `run_acme_preflight` (abort on failure), `issue_for_names`, reloads nginx for `ReissueSite` (unchecked), then `regenerate_mail_sni` (warning only).

### `regenerate_mail_sni`

`pub(crate)`. Regenerates the Postfix and Dovecot SNI maps so each `mail.<tenant>` hostname is served the tenant's own cert (per-tenant SAN strategy). The panel-host cert wired by `apply_mail_cert` remains the fallback for clients that do not send SNI. Idempotent: safe to call on every cert success and on every mail-domain create. If no mail tenant has a usable cert yet, the maps are written empty and Postfix/Dovecot keep using the fallback cert only. Does nothing when `build_mail_sni` returns `None`.

### `refresh_mail_sni_if_stale`

`pub(crate)`. The daily check from the renewal loop: rewrite and reload only when the wiring would change (the Dovecot file differs, or the legacy file still exists), or, with at least one tenant wired, when `sni-map.db` is missing or a wired cert/key file was modified after `sni-map.db` was last built. `postmap -F` embeds the PEM contents and Dovecot reads certs only on reload, so a renewal that did not go through `regenerate_mail_sni` (certbot's own timer) would otherwise keep being served stale until it expired. Returns whether it rewrote the maps.

### `MailSni` / `build_mail_sni`

`MailSni`: what the Postfix SNI map and the Dovecot `local_name` file should contain, plus `files` (every cert and key file the maps point at) and `wired` (tenant count). `build_mail_sni` returns `None` when the mail DB is unreachable, treated as "no mail configured yet": this is best-effort and must not break the cert path on a fresh install, and the files on disk are left as they are. A failed `SELECT name FROM virtual_domains` also returns `None` with a warning ("maps left as they are"): a failed query is not "no tenants"; that used to write empty maps, and Postfix and Dovecot then presented the default certificate for every `mail.<tenant>` until the next regeneration. Per tenant, a domain with no `mail_cert_pair_for` is skipped with an info log: a cert that does not list `mail.<d>` must not be wired (the client would get a name mismatch); falling back to the panel host default at least fails honestly, and the Domains page shows an Issue SSL button for the mail row. Wired tenants produce a Postfix line `mail.<d> <key> <fullchain>` and a Dovecot block `local_name mail.<d> { ssl_cert = <...; ssl_key = <... }`.

### `write_mail_sni`

Writes both files atomically (mode `0o644`) even when empty, which clears stale entries cleanly, and removes the legacy Dovecot file. Then `postmap -F hash:/etc/postfix/sni-map`: `-F` builds the hash DB from the absolute paths to the cert/key alongside the hostname key (embedding the file contents), which `tls_server_sni_maps` requires to actually pick up the file contents at handshake time. If `postmap` fails (Postfix not installed?) it only warns and returns Ok without reloading. Then `postconf -e tls_server_sni_maps=hash:/etc/postfix/sni-map` (idempotent: `postconf -e` just rewrites the line if the value already matches), reloads postfix and dovecot (errors ignored), and logs "regenerated mail SNI maps" with the wired count.

## `agent/src/handlers/swap.rs`

Swap: the one swap file the panel manages, `/swapfile`. When RAM runs out, Linux moves memory no process is touching into it instead of letting the OOM killer end a process. A hand-made `/swapfile` (the usual name) is simply taken over. Other swap areas (partitions, zram) are only listed, never changed.

### Constants

- `MIB`, `GIB`: 1024 * 1024 and 1024 MiB.
- `MIN_MB` = `512`, `MAX_MB` = `64 * 1024`: the smallest and largest swap file the panel makes, in MiB.
- `RAM_SPARE` = 256 MiB: RAM that must stay free after swapped-out memory is pulled back in.
- `TEMP_DISK_FLOOR` = 1 GiB: disk that must stay free while a temporary bridge file exists.

### `Paths`

`file` = `/swapfile`, `bridge` = `/swapfile.resizing`, `fstab` = `/etc/fstab`, `sysctl` = `/etc/sysctl.d/99-vps-panel-swap.conf` (`Paths::system`; tests point all four into a scratch dir). `bridge` is a temporary swap file that holds what RAM cannot while `file` is rebuilt; it only exists during a change (or after an interrupted one).

### `SwapArea`

One `/proc/swaps` row: `name`, `kind` (`file` or `partition`, as `/proc/swaps` says), `size_bytes`, `used_bytes`.

### `SwapStatus` (GET response)

- `path`: the managed file.
- `unsupported`: why this server cannot have a swap file (a container); `None` when it can.
- `file_bytes`: size of the swap file on disk; `None` when there is none.
- `active`: the file is in `/proc/swaps`.
- `size_bytes`: as the kernel uses it (a little under `file_bytes`); 0 when not active. `used_bytes` likewise.
- `in_fstab`: `/etc/fstab` turns it on at boot.
- `other`: every other active swap area.
- `leftover_bridge`: a temporary file an interrupted change left behind; the next save removes it.
- `swappiness`, `mem_total_bytes`, `mem_available_bytes`, `disk_total_bytes`, `disk_free_bytes`.
- `disk_reserve_bytes`: always kept free, the larger of 2 GiB and 10% of the disk.
- `min_mb`; `max_mb`: the largest swap file the disk takes now, the current file's space included.
- `busy`: a swap change is running (the swap lock is held).

### `SetSwapReq`

`size_mb` (0 turns swap off and deletes the file) and `swappiness`.

### `Snapshot`

Everything a swap change depends on, read at one moment: `file_bytes`, `file_disk_bytes` (the disk the swap file really takes; a sparse file takes less than its size; this is what removing it gives back), `bridge_bytes`, `areas`, memory totals, disk totals, `swappiness`, `in_fstab`.

### `Plan`

- `target`: swap file size after the change, bytes; 0 = no swap file.
- `from`: size of the swap file before the change.
- `swapoff`: the file is active and goes away or is rebuilt.
- `remove`: delete the existing file.
- `create`: write a new file of `target` bytes and turn it on.
- `bridge`: size of a temporary bridge swap file to turn on first; 0 = none.
- `moving`: memory in the file when it is swapped off.

### `swap_lock`

One process-wide `Arc<tokio::sync::Mutex<()>>`; `set` takes it with `try_lock_owned` and the spawned task holds it to the end, `get` reports `busy` from `try_lock`.

### `get`

Builds `SwapStatus` from `read_snapshot`, `unsupported`, `disk_reserve` and `max_mb`.

### `set`

Creates, resizes or removes the swap file and sets `vm.swappiness`, as a task (kind `system:swap`). Anything that would fill the disk or leave swapped-out memory nowhere to go is refused HERE, before anything changes (`plan` errors become Conflict). Swappiness must be 0..=200: kernels since 5.8 take up to 200 (meant for zram). A container (`unsupported`) is a Conflict, and so is a change already running ("a swap change is already running").

### `unsupported`

Inside a container the host owns memory and `swapon` is not allowed. `systemd-detect-virt --container` exits 0 and prints the container type inside one, and exits 1 and prints `none` otherwise (so a failed run also means "supported"). The message tells the operator to ask the provider for more RAM or swap.

### `read_snapshot`

Reads `/proc/meminfo` (`MemTotal:`, `MemAvailable:` through `handlers::diag::parse_meminfo`, KiB times 1024), the disk holding the swap file's directory, fstab, both files and `/proc/swaps`. Swappiness falls back to 60 when unreadable.

### `regular_file_size` / `disk_bytes`

`regular_file_size`: `(size, bytes on disk)` of a regular file, `None` when absent. Anything else at that path (a directory, a symlink) is the operator's and is left alone: it is a Conflict "exists but is not a regular file; move it away by hand first". `disk_bytes` = `st_blocks * 512` on unix (the file length elsewhere).

### `read_areas` / `parse_proc_swaps`

`/proc/swaps` rows after the header; sizes there are KiB. Test `parses_proc_swaps` pins a file row and a `/dev/zram0` partition row and that a header-only file is empty.

### `read_swappiness`

`/proc/sys/vm/swappiness`.

### `disk_space`

`(total, free)` bytes of the filesystem holding `dir`, from `statvfs` (blocks and blocks available times fragment size). Non-unix returns zeros.

### `disk_reserve` / `max_mb`

`disk_reserve`: disk a swap file may never take, the larger of 2 GiB and 10% of the disk, so it cannot push the disk past the 90% that raises the `disk.full` alert. `max_mb` = (free + the current file's real disk use - reserve) in MiB, capped at `MAX_MB`. Test `max_size_counts_the_current_file` pins 6 GiB free + 4 GiB file - 2.4 GiB reserve on a 24 GiB disk, and 0 with 1 GiB free.

### `plan`

What it takes to get from the snapshot to a `target_mb` swap file, or why it cannot be done now (the error strings are shown to the operator).
- Keep: an active file whose size rounds to `target_mb` keeps its size even outside the range the panel creates (a hand-made 500 MB one), so other changes (swappiness only) still save. `swapoff` = active and not kept; `remove` = a file exists and is not kept; `create` = target > 0 and not kept. A new file must be within `MIN_MB..=MAX_MB` ("A new swap file has to be between 512 MB and 64 GB.").
- Memory check: memory in the swap areas going away (`moving` from the file if swapped off, plus whatever the bridge holds) has to fit in free RAM less `RAM_SPARE`, plus free space on the disk swap that stays, plus the new file's free space (the whole target, or the kept file's free space). zram keeps its pages in RAM, so its free space is no extra room (areas named `/dev/zram*` are excluded). On failure, target 0 says turning swap off now would make Linux kill processes; otherwise it suggests "Pick at least" the shortfall rounded up to 512 MiB.
- Bridge: the old file is swapped off BEFORE the new one exists. When RAM (plus other disk swap and any existing bridge's free space) cannot take its memory meanwhile, a temporary bridge file does: size = (moving - spare) rounded up to MiB, plus `RAM_SPARE`. When such a bridge is needed but a bridge from an interrupted change is still active, the change is refused ("Try again when the server is less busy"); when the old bridge's free space plus the spare already covers `moving`, no new bridge is made and the change goes on.
- Disk check: only what the disk loses counts, `target - file_disk_bytes` when creating: the old file's blocks come back first, so rebuilding a full-size file at the same size needs no more disk. Free space after growth must stay at or above `disk_reserve` ("Not enough disk space ... The most that fits now is ..."). A bridge may dip into the reserve but never leave less than `TEMP_DISK_FLOOR` free after growth plus bridge.

Tests:
- `creates_keeps_and_rebuilds`: a fresh 2 GiB create is exactly `{ target, create }`; the same size on an active file does nothing; a resize swaps off, removes and creates, moving the used 100 MiB without a bridge; a file that exists but is not in use is rebuilt, never swapped off; size 0 swaps off and removes.
- `a_full_swap_file_grows_through_a_bridge`: with 300 MiB available, RAM takes 300 - 256 = 44 MiB and the bridge takes the rest plus a spare, `(1024 - 44) MiB + RAM_SPARE`; free space on another disk swap partition (`/dev/vda2`) counts as room (no bridge, and turning off is allowed); zram's does not, because its pages live in the same RAM (same bridge as without it, and turning off is refused).
- `keeps_a_hand_made_size_but_only_creates_sizes_in_range`: a 500 MiB file in use keeps its size so swappiness-only saves work, but a new 256 MiB, a new 500 MiB or `u64::MAX` is refused with the 512 MB to 64 GB message.
- `a_sparse_file_gives_back_only_the_disk_it_takes`: a 4 GiB file made with `truncate` takes no disk (and `swapon` refuses it); rebuilding it with 3 GiB free fails on disk space, and its 4 GiB are not counted as reusable space in `max_mb`.
- `refuses_what_memory_or_disk_cannot_take`: 3000 MiB in swap with 244 MiB of RAM to spare cannot be turned off and 1 GiB cannot hold it ("Pick at least 3 GB"); 3 GiB free on a 24 GiB disk leaves room for no swap file; rebuilding at the same size needs no more disk (passes with 1 GiB free); the bridge may dip into the reserve but never below 1 GiB free (4 GiB free less 1 GiB growth less a 2260 MiB bridge leaves 812 MiB, refused with "temporary").

### `Log` / `apply`

`Log` is the task's log callback (`dyn Fn(String) + Sync`). `apply` runs the whole change as the task does and returns false when it failed: on an error it logs `error: ...` and runs `clean_up`; either way it ends with `log_state` (so the last log line is `vm.swappiness = N` when readable).

### `execute`

Logs what is about to happen (create / rebuild / delete), then in order: make and `swapon` the bridge if `plan.bridge > 0`; `swapoff` the file (logging "this can take a minute" when it holds memory); `rm` the file; make and `swapon` the new file; set the fstab entry (present when `target > 0`); `drain_bridge`; `set_swappiness`.

### `make_swap_file`

Removes any old file at the path, creates it with `create_private`, on Btrfs runs `chattr +C` (Btrfs only swaps to a file that is not copy-on-write, and the attribute must be set while the file is empty), then `fallocate -l <bytes>` and `mkswap`. Every filesystem that can hold a swap file here (ext4, xfs, btrfs) allocates with `fallocate`. There is deliberately no `dd` fallback: after an ENOSPC it would write zeros until the disk is full.

### `create_private`

Swap holds other processes' memory, so the file is root-only from the start: created with `create_new` and mode `0o600` (non-unix: no mode).

### `fs_type` / `cmd`

`fs_type`: `findmnt -n -o FSTYPE --target <dir>`. `cmd` logs `$ program args`, runs it and logs each non-empty stdout line; an error becomes the step's error.

### fstab helpers: `fstab_line_is`, `fstab_has`, `fstab_with`, `fstab_without`, `set_fstab_entry`

`fstab_line_is`: true for an fstab entry (not a comment) whose device field is `file`, leading whitespace allowed. `fstab_with`: adds `<file> none swap sw 0 0` (with a newline before it if missing); an existing entry is kept as written. `fstab_without`: removes every entry for `file`; every other byte is kept. Test `fstab_entry_is_added_once_and_removed_without_touching_the_rest` pins: a commented `# /swapfile` line and a `/swapfile2` line do not count; adding is idempotent; removing restores the original plus its final newline; an entry the operator wrote (`\t/swapfile  swap  swap  defaults,pri=5  0 0`) is kept as written and removed whole; an empty fstab gets just the entry. `set_fstab_entry` writes only on change (mode `0o644`), logs it ("so it is used again after a reboot" when added), and runs `systemctl daemon-reload` because systemd turns fstab into its swap units (a failure there is only a warning). A missing fstab reads as empty.

### `drain_bridge`

Swaps off (when active) and deletes the bridge file: the one this change made, or one an interrupted change left.

### `set_swappiness`

Writes `/etc/sysctl.d/99-vps-panel-swap.conf` only when its content differs. Content: two comment lines ("Managed by vps-panel (Settings > Server > Swap)." and "How early Linux moves idle memory to swap: lower waits until RAM is nearly full.") and `vm.swappiness = <value>`, mode `0o644`. Runs `sysctl -w vm.swappiness=<value>` only when the live value differs.

### `clean_up`

After a failed step: an unused swap file is wasted (or half-written) disk, and an fstab entry for a file that is not in use makes the next boot report a failed swap unit. So any of the two files that exists but is not active is deleted, and the fstab entry is removed when the main file is not active. An ACTIVE bridge is left on with a log line ("saving again removes it"): draining it here could need more RAM than is free, and the next save does it with the same checks as any other change.

### `log_state`

Logs the swap file's size and use (or "No swap file is in use.") and the current `vm.swappiness`.

### `human`

Formats "4 GB", "1.5 GB", "512 MB" (GB = GiB, like the dashboard). Anything from one MiB short of a GiB up is shown in GB: the kernel counts a swap area one page short of its file, hence the MiB of slack. Test `human_sizes` pins `4194300 KiB` as "4 GB" and `1048572 KiB` as "1 GB", plus "1.5 GB", "512 MB", "0 MB".

### Test helpers and root-only tests

- `snapshot(file_mb, areas, avail_mb, free_gb)`: a 24 GiB disk (2.4 GiB reserve) with `free_gb` free and `avail_mb` of RAM available (1 GiB total RAM).
- `Cleanup`: on drop, turns the test's swap files (`swapfile` and `swapfile.resizing` in the scratch dir) off and deletes them with the scratch dir, even when an assert fails.
- `scratch(base)`: a scratch directory under `base` with a small fstab, cleaned up on drop.
- `creates_resizes_and_removes_a_real_swap_file` (`#[ignore]`, root only, run with `cargo test -- --ignored`, in `/var/tmp`): creates 512 MiB and checks the fstab line and sysctl file; grows to 1 GiB through a forced 64 MiB bridge, as when RAM cannot take what is in swap, and checks the bridge is gone and fstab has one entry; checks that the same size plans no create (nothing to do); turns off with size 0 and checks the file is gone and fstab restored.
- `a_failed_swapon_leaves_nothing_behind` (`#[ignore]`, root only, in `/dev/shm`): tmpfs cannot hold swap, so the file is written and then `swapon` refuses it; checks an `error:` line mentioning swapon, no file left, fstab unchanged, and that the last log line is `vm.swappiness = <value>`.

## `agent/src/handlers/system.rs`

Server-level operations: core service status, changing the panel hostname (or back to IP-only mode) as a task, the panel self-update (git pull plus `scripts/update.sh` in a transient systemd unit) with an SSH deploy-key hint when the fetch is refused, the root password, `apt-get upgrade`, and Linux user management (list, create, reset password, delete).

### `ServiceState` / `ServiceSpec` / `CORE_SERVICES` / `services_status`

`CORE_SERVICES` lists nginx (`nginx`, quick-install slug `nginx`), mariadb (`mariadb-server`, slug `mariadb`), postfix, dovecot (`dovecot-core`), pdns (`pdns-server`), rspamd, fail2ban, and the panel's own `vps-panel-agent` and `vps-panel` units (empty package = always counted as installed). `services_status` checks every service concurrently: installed through `dpkg_installed`, `systemctl is-active` / `is-enabled` stdout compared with `active` / `enabled` (`systemd_is`, `verb_to_state`).

### `dpkg_installed` / `dpkg_status_installed`

`dpkg-query -W -f=${Status} <pkg>`. dpkg's `${Status}` is `<want> <error> <state>`, and only the state (third word) says whether the package is there: a package on hold (`apt-mark hold`) reads `hold ok installed` and used to be shown as not installed. Test `a_held_package_is_installed` pins `install ok installed` and `hold ok installed` as installed and `deinstall ok config-files`, `install ok half-configured`, `unknown ok not-installed` and `""` as not.

### Constants

`ENV_PATH` = `/etc/vps-panel/.env`, `DOVECOT_CONF` = `/etc/dovecot/conf.d/99-vps-panel.conf`, `NGINX_VHOST` = `/etc/nginx/sites-available/vps-panel.conf`.

### `PanelHostReq`

- `host`: an empty string switches the panel back to IP-only mode (nginx becomes a `default_server`, cookies become non-Secure). Any non-empty value must be a real FQDN: Postfix refuses a numeric `myhostname`, and the panel's Origin checks expect a real name.
- `create_parent_zone` (default true): when `host` is a subdomain (3+ labels) whose apex is not yet managed in PowerDNS, also create a fresh top-level zone for the apex with the standard SOA/NS/A/AAAA/CAA seed records, then add an A record for the label inside it. Ignored in IP-only mode.
- `issue_ssl` (default true): after DNS is in place, run an ACME preflight (against 1.1.1.1) and, if it passes, issue a Let's Encrypt cert for `host`. Only on success is `COOKIE_SECURE=1` set and the nginx vhost re-rendered with the 443 server block; otherwise the panel stays HTTP-only so the operator can still log in. Ignored in IP-only mode.

### `set_panel_host`

Re-points the panel at a new hostname (or back to IP-only mode) as a `TaskTracker` job (kind `system:panel-host:<host>` or `system:panel-host:ip-only`) so the UI can stream live progress; returns the task id immediately. The work runs in a `tokio::spawn` background task (`run_panel_host_task`) that orchestrates the `.env` / Postfix / Dovecot / nginx rewrites, PowerDNS zone and record creation (with optional parent-zone bootstrap), Let's Encrypt issuance, and a deferred `systemctl restart vps-panel.service`. `COOKIE_SECURE` is written as `0` up front and only flipped to `1` if a cert lands: this is the entire point of the rewrite into a task, and the reason the old synchronous handler kept locking operators out over plain HTTP after a rename.

Synchronous checks before the task: the host is trimmed, lowercased and a trailing `.` removed (`panel.example.com.` is the same name; with the dot it reached nginx, Postfix and `.env` as typed and no managed zone matched it). A non-empty host is validated with `validate_fqdn` here so an invalid FQDN is a 400 from the handler, not a "task failed" the UI has to discover through SSE. A host that is an app's domain (panel.db `apps.subdomain`) is a Conflict: taking it over would take the app offline ("move the app to another domain first"). A plain site with that name is taken over inside the task (`take_over_site`).

### `run_panel_host_task`

IP-only mode uses the system mail host (`system_mail_host`), `server_name _`, `default_server` on, and the first interface IPv4 (fallback `127.0.0.1`) as `PANEL_HOST` in `.env`. Hostname mode uses the host for all of them, with `default_server` unless another enabled vhost already claims it (`other_default_server`).

Rollback of steps 1-4: they rewrite files that only take effect together, at the reload and the panel restart. When one of them fails, or nginx refuses the new vhost, everything goes back as it was (`PanelHostBefore::restore`, logged "putting .env, the mail settings and the panel vhost back as they were"). They used to stay: the next nginx reload (any site change) then switched the panel to the HTTP-only vhost while the running panel still set Secure cookies, and nobody could log in.

HTTPS from the start: when the panel already serves HTTPS under this name (`panel_vhost_serves_https` on the current vhost) and the certificate on disk is one nginx can go on serving (`panel_cert_usable`; a re-save, the Renew button), and SSL is requested, the vhost keeps its 443 block from step 4 on. Every run used to go through the HTTP-only vhost until the new certificate was there, and for that long a browser that had seen the panel's HSTS header refused to open the panel. Not for a name the panel is only now moving to: until its DNS is known to point here (step 7), the HTTP-only vhost is what keeps the panel reachable by IP. `.env` still starts with `COOKIE_SECURE=0`: the panel reads it at the restart in step 9, and by then step 8 has set it for the vhost that is in place. The inner block returns `Ok(true)` when the vhost with the certificate is the one in place.

Steps:
1. `.env`: rewrite with `COOKIE_SECURE=0` (`rewrite_env`, mode `0o640`); it is flipped back to 1 only if SSL succeeds below.
2. Postfix `myhostname = <mail_host>` (`postconf -e`).
3. Dovecot `postmaster_address = postmaster@<mail_host>` in `DOVECOT_CONF` (written only on change, `0o644`).
4. nginx vhost: HTTP-only for now (re-rendered with SSL after issuance), or with the certificate already there. Ensures the panel access file exists first (`handlers::panel_access::ensure_file`).
5. `nginx -t` before anything is reloaded or restarted. If the HTTPS vhost is refused, it may be the certificate on disk that nginx refuses (a key that is not its key), and the order in step 7 replaces the pair; so it falls back to the HTTP-only vhost (as every run used to) and tests again. `nginx_body` is then the vhost nginx has tested and is about to load.

After step 5, only now that the new vhost is in, a site with this name is taken over (`take_over_site`): removed for good, its panel.db rows too, so never before the test passed; a failure is a warning that nginx may keep serving the site instead of the panel. Then nginx is reloaded and postfix and dovecot restarted (all errors ignored).

6. DNS (skipped in IP-only mode). The name must end up answering with this server and nothing else (`dns::point_name_here`), whether it is the zone's apex or a label in it. From here on nothing may end the task before the panel restart in step 9: nginx already serves the new vhost (HTTP-only unless a certificate was there from the start) and the running panel still sets Secure cookies; an error here (PowerDNS down) used to leave it like that, so every DNS failure is only a warning (`dns_step_warning`: "add the record yourself"). Zone choice: the host itself if it is a managed zone; else the nearest managed ancestor (`find_parent_managed`); else, for 3+ labels with `create_parent_zone`, create the apex zone first and then add the label inside it (the "treat it like creating the main domain" path the user asked for); else, for 3+ labels without it, "DNS left to you"; else (a 2-label name) create a zone for the host. The IPv4 written: a public address on an interface is this server's for sure; a private one is not what the world reaches behind 1:1 NAT (AWS, GCP, Oracle), so then the usual rule (`server_ip::resolve_ipv4`) keeps the public address the hostname already resolves to (the interface address used to go into the public A record). No public IPv4 at all leaves DNS as is with a warning. IPv6 addresses come from `server_ipv6s`.
7. SSL, best-effort (hostname mode with `issue_ssl`). Failure leaves `COOKIE_SECURE=0` so the operator can still log in over HTTP at the new hostname. It runs `dns::preflight_acme_dns`, the same preflight every other certificate order runs, not the bare check: it also warns in the log when the name has an AAAA record that is not this server's (Let's Encrypt validates over IPv6 first, so with such a record the order fails although the A record is right, and nothing used to say why). Its record step finds the name as step 6 left it. Then `ssl::issue_for_names` for the host alone. If the order fails but the name reaches this server and `panel_cert_usable` says the cert on disk is still good, HTTPS is kept: a failed order on a re-save (the Renew button; a rate limit, say) used to leave the panel on plain HTTP next to a valid certificate, and a browser that had seen the HSTS header then refused to open it. Otherwise it logs that issuance failed and `COOKIE_SECURE` stays 0 so HTTP login still works.
8. SSL post-processing when a cert is usable: re-render the vhost with the 443 block, `nginx -t`, reload, point Postfix/Dovecot at the cert (`ssl::apply_mail_cert`, warning only) and flip `COOKIE_SECURE=1` (a failure is a warning "COOKIE_SECURE stays 0"). If the SSL vhost is refused, it goes back to the HTTP-only vhost so nginx can still reload and the panel stays reachable (`panel_vhost_to_http`). If no cert is usable but the HTTPS vhost was put in from the start (step 7 did not find the name on this server), it also goes back to HTTP-only: that vhost sends every visit, one by IP too, on to `https://<name>`, so the panel could not be reached at all; the HTTP-only vhost answers by IP, and it is what this case always ended on.

Then `handlers::mail_ip::ensure_at_startup` is spawned. Outgoing mail may use IPv6 only from the address the panel hostname publishes, and that name has just changed; the pin was looked at only when the agent started, so until then Postfix kept sending from the old name's address (or kept off IPv6). It is deliberately not run earlier in this task: it rewrites `main.cf` and puts the file back from a snapshot when Postfix refuses the result, which would undo a `postconf` made here in between (`myhostname` in step 2, the certificate in steps 7 and 8).

9. Schedule the panel restart: `systemd-run --on-active=5 --collect --unit=vps-panel-restart-after-rename.timer -- systemctl restart vps-panel.service`. 5s (`--on-active=5`) instead of 3s so the SSE `Done` event flushes through the panel's proxy before the panel goes down. `--collect`: without it a restart unit that once failed stays loaded and every later `systemd-run` under this name is refused. If scheduling fails the task FAILS ("Run `systemctl restart vps-panel` on the server to finish"): the new settings only apply once the panel restarts, and saying "done" here left the operator on a panel that never did.

Only one hostname change runs at a time (`create_alone`). The public IPv4 is read before anything changes (`panel_name_ipv4`), because the old hostname is one of the places it is known from. When the server has no public address of its own and the old and the new name point to different ones, the DNS record is left as it is and the log says so, and an A record that already names a public address of this server is kept (`own_a_record`). When Roundcube still signs in to the old mail name, the log says to change it (`webmail_name_warning`).

### `keep_pdns_addresses`

Keeps PowerDNS listening on this server's addresses, 30 s after the agent starts and after a hostname change. It only touches a `local-address` line of the installer's own form (IPv4 addresses, then `127.0.0.1`, maybe `::`): missing addresses are added, none is removed, and `local-address-nonexist-fail=no` is added so an address that is gone does not stop the service. An address whose port 53 another program holds is left out. PowerDNS restarts only when the file changed, and the old file goes back when it does not start.

### `PanelHostBefore`

What steps 1-4 overwrite, as it was before them: `.env`, the panel vhost, `DOVECOT_CONF` (raw bytes, `None` = absent) and Postfix `myhostname` (`postconf -h`). `restore` is best effort and writes again only what the task got to change (a file whose current content equals the snapshot is skipped; an absent original is removed), with modes `0o640` for `.env` and `0o644` for the others, then restores `myhostname`.

### `panel_vhost_serves_https`

Does this panel vhost have a 443 block for `host`: a line exactly `server_name <host>;` and a `listen` line (followed by a space or tab) containing `443`. Test `recognises_the_panel_vhost_that_is_on_https_for_a_name` (the hostname task keeps HTTPS on from its first step only for the name the panel already serves over HTTPS) pins: true for the HTTPS vhost of `p.example.com`; false for a name the panel is moving to (`new.example.com`, `example.com`), not the one it is on; false for the HTTP-only and IP-only vhosts and an empty vhost.

### `panel_vhost_to_http`

Puts the HTTP-only panel vhost in place and reloads nginx. When nginx refuses even that, `loaded` goes back: the vhost nginx runs now, which passed its test in step 5 (warning logged).

### `dns_step_warning`

"warning: DNS for `<host>` was not set up (`<e>`); add the record yourself".

### `panel_cert_usable`

Whether the panel's certificate directory `/etc/vps-panel/certs/<host>/` holds a pair nginx can serve for `host`: both `fullchain.pem` and `privkey.pem` there, the name listed as a SAN (`ssl::cert_covers`), and at least a day left (`ssl::cert_expiry` >= 1).

### `find_parent_managed`

Right-to-left label walk: returns the first (closest) ancestor of `host` that is in `zone_names`, or `None`. Same semantics as `_dns_ensure.ts::findParentManagedZone` on the panel side.

### `take_over_site`

The name was a site under Domains: remove that site so the panel serves it. nginx loads `site-*` before `vps-panel.conf`, so the site kept answering for the name (an empty folder site gave 403). The operator chose this name for the panel, so it takes over: the `site-<host>` vhost in sites-enabled and sites-available, the redirect files (`handlers::redirects::remove_domain_files`) and the panel.db `sites` and `redirects` rows are removed; DNS records and certificates are left alone (the handler already refused an app's domain). Logs only when something was there.

### `server_ipv6s`

This server's global IPv6 addresses (`ip -6 -o addr show scope global`); an AAAA on the panel's name may point at these and nothing else.

### `validate_fqdn`

At most 253 characters; must contain a dot (FQDN required); must not be an IP literal (Postfix rejects a numeric `myhostname`); conservative label charset `a-z 0-9 - .` (uppercase also allowed by the check, though the handler lowercases first). Every label must be non-empty, at most 63 characters, and not start or end with a hyphen: `a..b.com` and `-x.example.com` passed the earlier checks, Postfix does not start with such a `myhostname`, and the task failed at the DNS step after `.env` and the nginx vhost had been rewritten. Test `the_panel_hostname_has_whole_labels` pins accepted `panel.example.com`, `example.co.uk`, `a-b.example.com`, `xn--bcher-kva.example` and rejected `localhost`, `1.2.3.4`, a trailing dot, a leading dot, `..`, leading or trailing hyphen, `_`, and a 64-character label.

### `system_mail_host`

For IP-only mode: `hostname -f` when it is non-empty, contains a dot and is not an IP; else `vps-panel.local`.

### `current_panel_host`

`pub(crate)`. `PANEL_HOST` as it is in `.env` now, lowercased (empty when unreadable). The agent's own config is read once at start, so it still has the old value after a hostname change until the agent restarts. Used by `ssl.rs::live_panel_host`.

### `rewrite_env` / `replace_postmaster`

`rewrite_env` replaces the `PANEL_HOST=` and `COOKIE_SECURE=` lines of `.env` (appending either if missing) and keeps every other line. `replace_postmaster` rewrites every `postmaster_address` line keeping its indentation.

### `render_panel_vhost`

The panel vhost, always from `templates/panel_vhost.conf` (`PanelVhostTemplate`): HTTP only, or with the 443 block when `cert` (fullchain, privkey) is given; it also passes `ACME_WEBROOT` and the public peer locations (`panel_public_locations`). A hand-written HTTP-only copy used to be written on every hostname change and left out the upload limits, so until a cert was issued nginx refused any upload over its 1 MB default. `default_server` makes the panel answer requests by IP too, so it stays reachable while DNS for a new hostname has not reached this server yet; without it, saving a hostname before DNS pointed here sent the IP to another vhost's 404 and the domain to nowhere, and the operator was locked out.

Tests:
- `panel_vhosts_carry_the_peer_location_and_upload_limits`: every server block that proxies to the panel lets the servers of a network through to `/api/peer/` (past the access list) and carries the upload limits, since without them nginx refuses any body over 1 MB; the HTTPS redirect block proxies nothing. For both HTTP-only and HTTPS renders: `PEER_API_LOCATION`, `SNAPSHOT_PULL_LOCATION` and `TRANSFER_PULL_LOCATION` each appear once (`location ^~ /api/peer/`, `/api/snapshot-pull/`, `/api/transfer-pull/`); exactly 5 `proxy_pass http://127.0.0.1:10000;` (those three, uploads and `/`, all in the one block that proxies); one `location = /api/files/upload {` with `client_max_body_size 5g;` and `proxy_request_buffering off;`; `client_max_body_size 25m;` at server level in EVERY block (2 with SSL, 1 without), the redirect block included, so a POST to it gets its redirect rather than a 413; one `listen 80 default_server;`; the body starts with `# vps-panel-host:<name>`. Without `default_server` the vhost has `listen 80;` and no `default_server`.
- `the_https_panel_vhost_answers_acme_challenges_on_port_80`: the hostname task starts on this vhost when a valid certificate is already there and then orders the new one with it in place, so port 80 has to go on answering the HTTP-01 challenge next to the redirect. The part before `listen 443 ssl http2;` has `location ^~ /.well-known/acme-challenge/ {` and `return 301 https://p.example.com$request_uri;` and no `proxy_pass`; the 443 part has `ssl_certificate /c;` / `ssl_certificate_key /k;` and no acme-challenge.

### `other_default_server`

Whether an enabled vhost other than the panel's (compared by canonical path or file name) already claims `default_server` on port 80 (a `listen` line with `default_server` and without `443`): a second one fails `nginx -t`.

### `repo_dir`

`pub(crate)`. Where the source clone lives on disk. The operator passes their checkout path to `install.sh`, which writes it into `/etc/vps-panel/.env` as `REPO_DIR`; the agent reads it (from its environment) at request time. The fallback `/root/vps-panel-src` matches the documented convention for older installs that did not have the variable written by `install.sh`.

### `UpdateCheck` / `update_check`

- `behind`: commits the local clone is behind `origin/HEAD` (the upstream `@{u}`).
- `ahead`: commits the local clone is AHEAD of it. Non-zero usually means the operator made local edits on the VPS; the update button still runs `git pull --ff-only`, which fails cleanly in that case instead of silently rewriting their work.
- `fetch_error`: when the remote could not be reached (no network, no SSH key, etc.) the fetch failed and that is reported instead of pretending to be up to date.
- `up_to_date` = behind is 0 and the fetch worked.

`update_check` runs `git fetch` first (it updates the remote-tracking refs without touching the working tree); if the remote is unreachable the local HEAD is still reported so the UI can show "couldn't check, last known X". The current commit is the installed one (`installed_commit`, else `HEAD`), so an update that was rolled back is still offered although the clone is on the new commit. `commits_to_install`: `ahead` counts `@{u}..HEAD`, `behind` counts `<installed>..@{u}`.

### `installed_commit`, `settle_pending_update`

`/etc/vps-panel/installed-commit` is the commit the running agent and panel were built from. `install.sh` and `update.sh` write it, with the commit the clone had when the build began (`note_build_commit` in `scripts/common.sh`), so a pull during a long build is not recorded as installed; an agent that starts without the file records the clone's commit. `installed-commit.pending` is written before an update restarts the agent: when the panel is up 20 s after the agent started and the file is still there (the script was ended by that restart), the agent records the commit itself and removes the note about a failed update.

### `fetch_error` / `source_access_hint` / `publickey_hint`

`PANEL_DEPLOY_KEY` = `github_vps_panel`, `ROOT_SSH_CONFIG` = `/root/.ssh/config`. `fetch_error` runs `git -C <dir> fetch --quiet` through `exec::run` (so with the agent's own `GIT_SSH_COMMAND`) and returns its stderr plus, when it applies, a hint. `source_access_hint` reads `origin`'s URL and root's ssh config for `publickey_hint`.

`publickey_hint` answers only for "Permission denied (publickey)" (case-insensitive) on an SSH remote (`ssh_remote`). Two cases:
- Origin goes through an SSH Host alias (a Host block named like the host, or a host without a dot): the server behind the alias refused that alias's key, so the key is not authorized on the repository; add its public key as a deploy key (read access is enough) or to an account that can read the repository; test with `ssh -T <user>@<alias>`.
- Origin names the host itself: the panel runs git with its own `GIT_SSH_COMMAND`, so ssh offers only the keys it finds on its own (default-named ones such as `/root/.ssh/id_ed25519`, `id_rsa`, and the `IdentityFile` of a Host block in root's config whose name matches the host); a `core.sshCommand` set in the clone is ignored, so a key named only there is never offered. The fix: point origin (`git remote set-url`) at the alias of the panel's deploy key (a block whose alias or key file name is `github_vps_panel`, or the only block that reaches the host); with no block reaching the host, a `printf ... >> /root/.ssh/config` that adds a `github_vps_panel` block (citing FIRST_INSTALL.md, Installing from a private fork) plus the `set-url`; with several, list their aliases and `set-url ... <alias>`.

`ssh_remote` parses `ssh://[user@]host[:port]/path` and scp-like `[user@]host:path` (user defaults to `git`); other URL schemes and local paths give `None`. `HostBlock` / `host_blocks` parse ssh_config `Host` blocks (key and value split on whitespace or `=`, quotes stripped, the first `HostName` / `IdentityFile` kept, a `Match` line ends a block); `alias` is the first name without wildcards (`*`, `?`, `!`), `reaches` compares `HostName` case-insensitively.

Tests: `a_plain_host_origin_is_pointed_at_the_deploy_keys_alias` (mentions that `core.sshCommand` is ignored and default-named keys, ends with the `set-url` to `github_vps_panel`); `the_one_block_for_the_host_is_the_deploy_key` (`Host=panel "gh-*"` with `hostname = GitHub.com` is the only block reaching github.com, a `Match` block is skipped, an `ssh://deploy@github.com:22/...` origin with an upper-case error message gives `deploy@panel:owner/repo.git`); `without_a_block_for_the_host_the_hint_adds_one` (the exact `printf` and `set-url`); `several_blocks_and_none_the_deploy_key_are_listed` ("one of a, b" and `<alias>`); `an_alias_origin_means_its_key_is_not_on_the_repository` (names `~/.ssh/github_vps_panel` and its `.pub`, ends with `ssh -T git@github_vps_panel`, no `set-url`; an unknown alias says "the remote refused the key behind it"); `other_failures_get_no_hint` (DNS failure, https origin, local path, empty origin). The unix-only async test `the_update_check_fetches_with_the_agents_ssh_command` builds a clone whose `core.sshCommand` is a fake ssh that works and an origin host that does not resolve, and asserts `fetch_error` still reports a failure: the check must fetch with the agent's `GIT_SSH_COMMAND`, which overrides `core.sshCommand`, or it would pass where the update fails.

### Self-update constants

- `SELF_UPDATE_UNIT` = `vps-panel-self-update`. `update.sh` runs as this transient systemd unit, outside the agent's cgroup: it restarts the agent near the end, which would otherwise kill the script (and everything it printed) along with the agent.
- `SELF_UPDATE_LOG` = `/var/log/vps-panel/self-update.log`: the full `update.sh` output, truncated at the start of each run.
- `SELF_UPDATE_EXIT` = `/var/lib/vps-panel/self-update.exit`: `update.sh`'s exit code, written by the wrapper once the script ends.
- `SELF_UPDATE_LOG_TAIL_BYTES` = `200_000`: the tail of the update log copied into the task when the next agent settles it.

`self_update_exit_code` parses the exit file; `self_update_unit_active` is `systemctl is-active --quiet vps-panel-self-update.service`.

### `pump_update_log`

Streams lines appended to the update log since `offset` into the task and returns the new offset; an unterminated last line waits in `partial` until its newline arrives.

### `finalize_self_update`

Settles self-update tasks the previous agent left running (`tasks.unfinished_self_updates`); spawned at every agent start. `update.sh` restarts the agent BEFORE it restarts the panel, so this waits for the script to exit (polling every 2 s, at most 15 minutes), then records its real outcome and full output. Before this every such task was marked succeeded, whatever `update.sh` did. When the unit is no longer active it waits 2 s more and reads the exit file once, since the wrapper writes it right after the script ends. Verdicts: exit 0 = success; another code = failure; no exit code and no log = success "completed via agent restart (no update log from this run)", because the task was started by an agent older than this mechanism, where `update.sh` ran as its child and never wrote a log file or an exit code; no exit code but a log = failure (killed, or still running after 15 minutes). The appended text is `[the agent was restarted by update.sh]`, the log tail (cut at a char boundary to the last `SELF_UPDATE_LOG_TAIL_BYTES`, with a pointer to the full log) and the verdict. On failure it calls `notify::self_update_failed` for the first task itself: the task is settled here through `tasks.finalize_persisted`, not through `TaskHandle::finish`, so nothing else tells the notification channels about a failed update.

### `self_update`

Refused (Conflict) while any task is running: `update.sh` restarts the agent, which kills every task it is running (an app build included) and loses their work, so the operator waits for them instead. Also refused while the self-update unit is active. Task kind `system:self-update`:
1. `git fetch`, then `git pull --ff-only`, streamed into the task. `--ff-only` refuses if the local clone has diverged: better to fail loud than silently rewrite the operator's manual edits. A failure logs the exit code or error plus `source_access_hint` on the collected output, and fails the task.
2. Runs `update.sh` in its own transient unit so the agent restart it performs near the end cannot kill it. Its output goes to `SELF_UPDATE_LOG` and its exit code to `SELF_UPDATE_EXIT`; this task tails the log until the agent is restarted, and the next agent settles the task from the exit code (`finalize_self_update`). It removes the old exit file, ensures `/var/log/vps-panel` (`0o755`), truncates the log, and runs `systemd-run --unit=vps-panel-self-update --collect --property=EnvironmentFile=/etc/vps-panel/.env --property=OOMPolicy=continue --setenv=HOME=/root --property=StandardOutput=append:<log> --property=StandardError=append:<log> /bin/bash -c 'bash "$1"; echo $? > "$2"' vps-panel-self-update <REPO_DIR>/scripts/update.sh <exit file>`. `OOMPolicy=continue` because the default (`stop`) ends the whole unit when the kernel kills one process in it for memory (the panel build on a small server): `update.sh` never got to its failure path and the wrapper wrote no exit code. The task tells the operator the stream cuts off when the agent and panel restart and to refresh after about 30 s, when the task is completed with `update.sh`'s real result.
3. Tails the log every second into the task until the agent is restarted; the next agent settles the task from the exit code (`finalize_self_update`). If the exit code arrives first: 0 finishes ok ("panel restarting"); non-zero fails ("The running panel was not replaced unless the log above shows the swap step"); a unit that ended without an exit code (`-1` after a 2 s grace) fails; still running after an hour fails, pointing at the log.

### `start_self_update` / `auto_update_loop`

`self_update` (the HTTP handler) is a thin wrapper around `start_self_update(state, reason)`, which holds the whole flow above; `reason`, when given, is logged as the task's first line. Both the Update button and the daily automatic update use it, so they share the busy checks and the task kind `system:self-update`.

`auto_update_loop` is spawned at agent start (`main.rs`). It waits 10 minutes, then wakes every hour and runs `auto_update_tick`:
- Off when the setting `panel.auto_update` is `"0"`; any other value, or no row, is on (on by default). The panel's Settings > Panel toggle writes it (`setPanelAutoUpdateAction`).
- Due when `panel.auto_update.checked_at` (unix seconds) is missing, in the future (a clock moved back) or at least 24 h old (`auto_update_due`), so agent restarts, including the one an update causes, do not check again.
- Not while any task runs or the self-update unit is active: the tick returns without saving, so it tries again the next hour.
- Otherwise it saves `checked_at`, runs `fetch_error` and `commits_to_install`, and `auto_update_plan` decides: a fetch error, `behind` 0, or a diverged clone (`ahead` > 0) are skipped with a reason; only a plain fast-forward installs. A version `/etc/vps-panel/failed-update` names is held back (`failed_update_hold`): after a failed restart at once, after a failed build when it was tried `FAILED_BUILD_TRIES` (3) times. The Update button does not look at that file. The outcome text goes to `panel.auto_update.result` and the started task id (or empty) to `panel.auto_update.task`, shown under the toggle. A failed automatic update is reported like any failed panel update.

Tests: `auto_update_is_on_unless_switched_off`, `auto_update_checks_once_a_day`, `auto_update_installs_only_a_plain_fast_forward`.

### `set_root_password`

Resets the Linux `root` password by piping `root:<pw>\n` into `chpasswd`. It lets the operator recover web-console access (Hetzner / OVH console-login auth) without leaving the panel UI. The source comment added that SSH still will not accept passwords because `install.sh` sets `PasswordAuthentication no`; that is out of scope for this endpoint and noted on the panel side (the SSH server settings in `ssh.rs` can turn password login back on). Password at least 12 characters, no newlines.

### `apt_upgrade`

Task `system:apt-upgrade`: `apt-get update -q`, then `apt-get upgrade -y -q -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold`, streamed, with `DEBIAN_FRONTEND=noninteractive`, `NEEDRESTART_MODE=a`, `APT_LISTCHANGES_FRONTEND=none`. A non-zero exit or error fails the task.

### `SystemUser`

`name`, `uid`, `home`, `shell`, plus: `is_human`, true for real operator accounts (UID >= 1000) and `root`, so the panel can render two tables (human accounts in the manageable section, service users such as www-data and redis elsewhere); `sudo`, true when the user is in the `sudo` group on Debian/Ubuntu, so the /users page can flag administrative accounts at a glance; `reserved`, in `RESERVED_SYSTEM_USERS`: password reset and delete are refused, so the page hides them (e.g. `ubuntu`, which has a human-range UID).

### `list_system_users`

Lists Linux users that are sensible candidates for running a cron job (or, in the future, owning an app folder, an SSH keypair, etc.). Reads `/etc/passwd` directly (format `name:passwd:uid:gid:gecos:home:shell`) instead of running `getent` so it works in any environment. Filter: root (UID 0) always; otherwise UID >= 33, which covers `www-data` (UID 33 on Debian/Ubuntu), `apps`, `redis`, real human accounts (UID >= 1000), etc., and excludes the classic low-UID pseudo-users (`daemon`=1, `bin`=2, `sys`=3, `mail`=8, ...) that no operator runs cron jobs as; plus an explicit name blocklist for noisy or dangerous service accounts so they do not clutter the dropdown: `nobody`, `messagebus`, `sshd`, `_apt`, and any `systemd-*`. Sorted with `root` pinned first (the obvious default in the UI), the rest alphabetical, then deduplicated by name.

### `read_group_members`

Parses `/etc/group` (`name:passwd:gid:members,comma,separated`) and returns the members of the group `group_name`. Empty on an I/O error or a missing group; callers treat that as "no one is in the group", the safe default for the sudo flag in the UI.

### `CreateSystemUserReq` / `CreateSystemUserResp`

`sudo` (default false): add the new user to the `sudo` group so they can run privileged commands; off by default keeps regular developer accounts safe, and the operator can turn it on explicitly. `shell` (default `/bin/bash` when empty, so SSH lands in a usable shell): restricted to `ALLOWED_SHELLS` so the operator cannot mistype themselves into a broken account. The response carries `name`, `uid`, `home`.

### `RESERVED_SYSTEM_USERS`

`pub(crate)`. Account names the panel refuses to (re)create, reset or delete. `useradd` would refuse most of them anyway with "user already exists", but a clearer 400 with a friendly message comes before shelling out. The list: root, daemon, bin, sys, sync, games, man, lp, mail, news, uucp, proxy, www-data, backup, list, irc, gnats, nobody, _apt, systemd-network, systemd-resolve, systemd-timesync, messagebus, sshd, syslog, uuidd, tcpdump, tss, landscape, fwupd-refresh, pollinate, ubuntu, mysql, mariadb, postgres, redis, pdns, rspamd, dovecot, dovenull, postfix, _rspamd, vps-panel, vmail, apps. `vmail` and `apps` are made by `install.sh`: `vmail` (uid 5000, in the human range) owns every mailbox under `/var/vmail`, and `apps` every app under `/srv/apps`, so deleting either one with its home wiped them all.

### `ALLOWED_SHELLS`

`/bin/bash`, `/bin/sh`, `/bin/zsh`, `/usr/bin/bash`, `/usr/bin/zsh`, `/usr/bin/fish`, `/usr/sbin/nologin`, `/bin/false`.

### `is_safe_unix_name`

`pub(crate)`. Mirrors `useradd`'s `NAME_REGEX` on Debian, `^[a-z_][a-z0-9_-]*[$]?$`, max 32 characters (the trailing `$` form is not accepted here).

### `create_system_user`

Creates a Linux account with `useradd -m`, then pipes `<name>:<pw>\n` into `chpasswd`, and with `sudo` runs `usermod -aG sudo <name>`. The account gets a home directory (in `/home/<name>`) and the requested login shell (default `/bin/bash`) so the operator can SSH in as that user once a key is added (or password auth is enabled). Idempotency: 409 when the user already exists (`getent passwd <name>` exits 0 when it exists, 2 when not); an existing account's password is never silently reset, which would mask typos and hide a security event behind a "create" call.

Validation: the name (trimmed, lowercased) through `is_safe_unix_name` and not reserved; password at least 12 characters, no newlines, and no `:` because `chpasswd` uses `:` as the field separator and a colon would shift the rest of the password into chpasswd's "newpw" (new password) slot; shell in `ALLOWED_SHELLS`.

Preflight: writes and removes a probe file `/home/.vps-panel-probe-<pid>` to confirm the agent can write under `/home` (it may be read-only or full, or the agent may still run under an old unit file with `ProtectHome=`). Otherwise `useradd` would crash at its home-directory step (step 2) with exit 12 ("cannot create directory") AFTER it had already inserted the `/etc/passwd` entry, leaving a zombie user behind. The error message must NOT suggest adding `ReadWritePaths=` or any other sandbox option to the unit: those put the agent in a private mount namespace, and mounts made from the panel terminal then never reach the host. It suggests running `./scripts/update.sh`, which installs the current unit that does not restrict `/home`.

Steps:
1. `useradd -m -s <shell> <name>`. On ANY failure, `userdel -f` wipes the partial entry so the operator can retry without hitting the "already exists" guard: exit 12 ("cannot create home directory") and 13 ("cannot create mail spool") both leave a half-built account behind that nothing else cleans up.
2. `chpasswd`. On failure the account would exist with a locked password, which is worse than no account at all, so it is removed with `userdel -r -f` (best effort) and the error reported.
3. Optional sudo group. A failure there does NOT tear down the account (the user still has a working login); the error is returned so the panel surfaces it.
4. Re-reads `/etc/passwd` to confirm and take the uid and home for the response (an internal error when the user is missing after `useradd`).

### `set_system_user_password`

Resets an existing user's password, the same pipeline as `set_root_password` (`<name>:<pw>\n` into `chpasswd`). Refuses `root` (operators must use the dedicated `/system/root-password` endpoint, which is what the existing UI calls) and the reserved system accounts, so a fat-fingered request cannot, say, lock the postgres service. Password at least 12 characters, no newlines or colons. `NotFound` when `getent` does not know the user.

### `DeleteSystemUserQuery` / `delete_system_user`

`remove_home` (default false, the cautious choice; the panel UI confirms before turning it on): pass `-r` to `userdel` so the home directory and mail spool are deleted too. `delete_system_user` refuses `root` and the reserved accounts (those are the OS's responsibility) and answers `NotFound` for an unknown user. Without `force` it is a 409 when nobody could log in over SSH without this account (`ssh::user_removal_lockout_reason`). Without `remove_home` the account is removed but the home directory stays as a salvage option. Before deleting it runs `pkill -KILL -u <name>` (best effort; pkill returns 1 when nothing matched, which is fine) because `userdel` refuses with exit 8 while the user is logged in. `-f` is always passed: it tolerates a missing home dir or mail spool when `-r` is set, and also cleans up half-built accounts left by an earlier failed `useradd -m` (an `/etc/passwd` entry with no `/home/<name>`).
