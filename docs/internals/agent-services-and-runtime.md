# Agent services and runtime

This is the per-file reference for the agent's systemd, Tailscale, task, terminal and notification handlers, the task tracker (`ipc/tasks.rs`), the agent entry point (`main.rs`), the nginx templates (`nginx_template.rs`), the notification system (`notify.rs`) and the server address logic (`server_ip.rs`). It holds what the source comments of these files used to say, anchored to the file and symbol each fact belongs to. `docs/INTERNALS.md` is the overview; read it first for how the panel, the agent and the host fit together.

## `agent/src/handlers/systemd.rs`

The Services page's backend: list systemd services and start, stop, restart, reload, enable or disable one. `is_safe_unit_name` is also used by other handlers.

### `list_services`

Runs `systemctl list-units --type=service --all --no-pager --no-legend --plain` and parses it with `parse_list_units`, then adds the services that output misses.

Why the second step: `list-units` only has the units systemd keeps in memory, and it drops a service that is stopped and disabled. A service stopped from the panel (an app, or fail2ban stopped from the Firewall page) therefore left the list, and with it the only place to start it again and the Logs page's unit menu. The unit files say which services are installed and disabled, so the handler also runs `systemctl list-unit-files --type=service --state=disabled --no-pager --no-legend --plain` (a failure counts as empty output) and picks the ones not yet listed with `disabled_units_not_listed`.

For those it runs `systemctl show --no-pager -p Id,LoadState,ActiveState,SubState,Description -- <units...>`. `show` loads each unit for the answer, so a stopped one reads `loaded inactive dead`, exactly as it did in `list-units` while it was enabled. The rows are built by `rows_from_show` and appended, then the whole list is sorted by lowercase unit name, which is the order `list-units` gives. The re-sort only happens when something was added.

### `parse_list_units`

Parses the rows of `systemctl list-units --plain --no-legend`: whitespace-separated unit, load, active, sub, and the rest of the line joined with single spaces as the description. Lines with no unit are skipped.

### `disabled_units_not_listed`

Returns the services in `systemctl list-unit-files --state=disabled` output (columns: unit, state, preset) that `rows` does not already have. Only lines whose second field is exactly `disabled` count. Only names ending in `.service` are kept; templates (`getty@.service`, any name ending `@.service`) are left out because they are not units and cannot be started; names failing `is_safe_unit_name` are dropped (they go onto a `systemctl` command line). Duplicates are removed, input order kept.

### `rows_from_show`

Builds one `ServiceRow` per unit in `wanted` from the blocks `systemctl show` prints (blank-line separated `Key=Value` lines, properties in systemd's own order, keyed by `Id=`). A unit `show` did not answer for is still listed, as stopped: load `loaded`, active `inactive`, sub `dead`, empty description, so it remains there to be started.

### `service_action`

Accepted actions: `start`, `stop`, `restart`, `reload`, `enable`, `disable` (anything else is `Invalid("unsupported action: ...")`). The unit must pass `is_safe_unit_name`. The command is `systemctl <action> -- <unit>`: the `--` is required because a unit name may start with `-` (`-.mount` is a real unit), and without it `--help` was read as an option and reported as a successful action.

### `is_safe_unit_name`

Non-empty, under 200 characters, only ASCII alphanumerics and `-`, `_`, `.`, `@`, `:`, and no `..`.

### Tests

- `a_stopped_and_disabled_service_stays_in_the_list`: parses a `list-units` sample (including a `not-found` fail2ban row), then a `list-unit-files --state=disabled` sample whose columns are unit, state, preset. Pins that the missing list leaves out the one already listed (`nginx.service`), the template (`serial-getty@.service`), non-services (`ssh.socket`) and an unsafe name (`evil;rm.service`), giving exactly `console-getty.service`, `redis-server.service`, `vps-app-shop.service`. The `show` sample has properties in systemd's own order, not the order asked. Pins that a unit `show` had no answer for (`vps-app-shop.service`) is still present as `dead`, so it can be started.
- `nothing_is_added_when_every_disabled_service_is_loaded`: no additions when the only disabled service is already listed, or when the unit-file output is empty.

## `agent/src/handlers/tailscale.rs`

Tailscale on this server. The quick-install recipe calls `install` for Tailscale's apt repository and the package; everything after that goes through the `tailscale` CLI, which talks to tailscaled: status, log in (a browser link or an auth key), settings, connect, disconnect, log out.

Logging in waits for a person: `tailscale up` prints a link and blocks until someone signs in with it. So it runs as a task (kind `tailscale:up`), and the link is also kept in `LOGIN` for `GET /tailscale/status`, which the Apps dialog polls. Security: whoever opens that link can put this server in THEIR tailnet, so the panel shows the link (and the status) to admins only.

### Constants

- `KEYRING`: `/usr/share/keyrings/tailscale-archive-keyring.gpg`. `SOURCES_LIST`: `/etc/apt/sources.list.d/tailscale.list`.
- `FORWARDING_CONF`: `/etc/sysctl.d/99-vps-panel-tailscale.conf`. IP forwarding, which an exit node needs (Tailscale's own instructions). Written when the panel turns the exit node on; removed when it turns it off and no other route is advertised. `FORWARDING` is its exact content (a "Managed by vps-panel" header line, `net.ipv4.ip_forward = 1`, `net.ipv6.conf.all.forwarding = 1`).
- `ADMIN_MACHINES`: `https://login.tailscale.com/admin/machines`, where the tailnet admin approves machines and exit nodes.
- `LOGIN_KIND`: `tailscale:up`.
- `LOGIN_WAIT`: 15 minutes, how long a login waits for someone to open its link (also passed as `up --timeout=900s`).
- `READ_TIMEOUT`: 8 s, for reads (status, prefs). The Apps page waits for these.
- `CLI_TIMEOUT`: 45 s, for commands that change something (`set`, `up`, `down`, `logout`).

### `Login`, `LOGIN`, `LOGIN_START`

`Login` is the login task still running, if any: its `task_id`, the `cancel` notifier, and `auth_url`, the link `tailscale up` printed, kept until the task ends. `LOGIN` holds it (std mutex). `LOGIN_START` (tokio mutex) serialises starting a login, so two clicks cannot leave two `tailscale up` running with only one of them cancellable.

### `install` and `install_steps`

Quick install: Tailscale's apt repository for this distro and release, the package, and tailscaled enabled. It writes the same two files Tailscale's manual install writes, so either way of installing ends in the same state. On success the task logs "Tailscale installed. Next: Log in on the Tailscale card to add this server to your tailnet." and finishes true; any error is logged and the task fails.

Steps (`[1/5]` to `[5/5]` in the log):

1. Read `/etc/os-release`, get distro and codename with `apt_release` (error: Tailscale's apt repository covers Ubuntu and Debian only, or no codename). Download `https://pkgs.tailscale.com/stable/<distro>/<codename>.noarmor.gpg` with `curl -fsSL --proto =https --max-time 120 -o <tmp>` into a temp file. A non-zero curl exit says the release may be too new or too old for Tailscale's repository and points at `<base>/`. The bytes must pass `looks_like_pgp_key`, then are written to `KEYRING` mode `0644` with `fs_atomic::write`.
2. Write `SOURCES_LIST` (`sources_list`) mode `0644`.
3. to 5. `apt-get update`, `apt-get install -y tailscale`, `systemctl enable --now tailscaled`, each with `DEBIAN_FRONTEND=noninteractive`, output streamed to the task; a non-zero exit fails the install.

### `apt_release`

Returns `ubuntu` or `debian` and the release codename from `/etc/os-release`, as pkgs.tailscale.com names them. Values are trimmed, unquoted (double or single) and lowercased. `ID=ubuntu` uses `VERSION_CODENAME`, else `UBUNTU_CODENAME`; `ID=debian` uses `VERSION_CODENAME`; an Ubuntu derivative (`ID_LIKE` containing the word `ubuntu`, e.g. Linux Mint) uses its Ubuntu base (`UBUNTU_CODENAME`) and distro `ubuntu`. Anything else is `None`. The codename must be non-empty and only ASCII lowercase letters, because it goes into a URL and an apt line.

### `sources_list`

Byte for byte the `<codename>.tailscale-keyring.list` Tailscale serves: a `# Tailscale packages for <distro> <codename>` line and `deb [signed-by=<KEYRING>] https://pkgs.tailscale.com/stable/<distro> <codename> main`.

### `looks_like_pgp_key`

A binary (non-armored) OpenPGP public key starts with a public-key packet (tag 6), in the old packet format (`0x80` bit set, tag in bits 2 to 5) or the new one (`0xC0`, tag in the low 6 bits). Size must be 64 bytes to 1 MiB. Purpose: catch an error page or an empty body before apt does, with a clearer message.

### `TailscaleStatus`

The `GET /tailscale/status` answer. Fields:

- `installed`: the `tailscale` command exists.
- `version`: short version, e.g. `1.90.6` (the part before the first `-` of `Version`).
- `daemon`: `systemctl is-active` of tailscaled's unit.
- `server_hostname`: the server's own hostname (`/proc/sys/kernel/hostname`), which is the tailnet name when none is set.
- `backend_state`: `Running`, `NeedsLogin`, `NeedsMachineAuth`, `Stopped`, `Starting` or `NoState`.
- `auth_url`: the link that logs this server in, while a login waits for it.
- `login_task`: the login task still running, so a reopened dialog can follow it.
- `node`: this server as the tailnet sees it.
- `tailnet`.
- `user`: the account this server is logged in as.
- `peers`: online first, then by name (case-insensitive).
- `health`: tailscaled's own warnings.
- `prefs`.
- `error`: why status could not be read (tailscaled down, timeout).

### `Node`

`dns_name` is the MagicDNS name without the trailing dot. `last_seen` is RFC 3339, only for a machine that is offline. `exit_node`: this server sends its internet traffic through that machine. `exit_node_option`: that machine offers itself as an exit node.

### `Prefs`

The settings the panel edits, plus the ones it only shows. `hostname` empty means the server's own hostname. `exit_node` means both `0.0.0.0/0` and `::/0` are advertised. `advertised_routes` are subnet routes set by hand (`tailscale set --advertise-routes`), i.e. advertised routes other than the two default ones. `shields_up` is shown only.

### `read_all`

Runs `tailscale status --json`, `tailscale debug prefs` and `systemctl is-active <daemon_unit>` concurrently, and reads the hostname. A `NotFound` error means not installed (returns with `installed: false`). Any other error sets `installed` and `error`. The status JSON is parsed whatever the exit code: the JSON is the answer, and the text on stderr only matters when there is none (then `error` is `first_line` of stderr, else stdout, else "tailscale status gave no answer").

Link visibility rule: a link is shown only while a login started here waits for it, because tailscaled keeps an unused link after `tailscale logout`, and after the login task gave up. So with a live `LOGIN`, `login_task` is set and `auth_url` falls back to the link captured from the CLI output when status had none; without one, `auth_url` is cleared. The link is also cleared whenever `backend_state` is anything other than `None`, `NeedsLogin` or `NoState`.

### `apply_status`

Fills the status from `tailscale status --json`. `Self` becomes `node` only when it has an address or a DNS name: before the first login `Self` is a placeholder with no address. `user` is `User[<UserID>].LoginName` when `UserID` is non-zero. Peers are sorted online first, then by lowercase name.

### `node`

Builds a `Node`. `LastSeen` is the zero time (`0001-01-01T00:00:00Z`) for never or for online right now, so `last_seen` is set only when offline and not starting with `0001-`.

### `parse_prefs`

Reads `tailscale debug prefs`, which is ipn.Prefs as JSON: `Hostname`, `RunSSH` (ssh), `RouteAll` (accept routes), `CorpDNS` (accept DNS), `AdvertiseRoutes`, `ShieldsUp`.

### `text`, `strings`

JSON string trimmed, empty becomes `None`; array of such strings.

### `Options`, `LoginReq`, `Steps`

`Options` is what the panel sets. Login applies all of it (`up --reset`); a save on a logged-in server changes exactly these and keeps the rest (`set`). `hostname` is the name on the tailnet, empty for the server's hostname; `ssh`, `accept_routes`, `accept_dns`, `exit_node`. All default when absent. `LoginReq` flattens `Options` and adds `auth_key`, empty meaning log in with a link. `Steps` is the list of lines the non-task endpoints return.

### `login` and `start_login`

Validates the hostname (`check_hostname`) and key (`check_auth_key`), reads status, refuses with `Conflict` when not installed or when `refuse_login_in` objects. Then, under `LOGIN_START`, another click on Log in replaces a login still waiting (a fresh link, or an auth key after all): `cancel_login` stops it, a new `tailscale:up` task is created, `LOGIN` is set with no link yet, and `run_login` is spawned. Returns the task id.

### `refuse_login_in`

A server that is logged in changes settings, connects or logs out; it does not log in again. `Running`, `Starting`, `Stopped` and `NeedsMachineAuth` are refused with "this server is already logged in to Tailscale (<state>); log out first to use another account". `NeedsLogin` and `NoState` pass.

### `Outcome`, `run_login`

`Outcome` is `Connected`, `NeedsApproval`, `CliExit(code)`, `CliError`, `Cancelled`, `TimedOut`. `run_login` starts the task, runs `login_steps`, clears `LOGIN` only if it still names this task, then finishes the task.

### `login_steps`

1. `prepare_login`; its steps are logged; an error fails the task.
2. The auth key is handed to tailscale in a file, never on a command line (visible in `ps`) or in the task log. The file is in `/run` (RAM, see `write_key_file`) and goes when `key_file` drops, right after the CLI run.
3. `--force-reauth` is added when status had `HaveNodeKey: true` and `BackendState: NeedsLogin`: `up` asks for a new link by itself only when there is no node key, and a server whose key expired still has one.
4. The CLI path comes from `cli_path`. The task logs the command (with `--auth-key=file:<path>`, not the key) and, for a link login, "Waiting for someone to open the login link (up to 15 minutes)...".
5. Four futures race: the CLI run (each output line is logged and fed to `LinkWatcher`; a found link is stored in `LOGIN.auth_url` if `LOGIN` still names this task; exit 0 is `Connected`, other codes `CliExit`, spawn errors `CliError`); `logged_in` (because `up` itself can miss the moment, e.g. an expired key re-used the same link, so tailscaled's state is what counts); the cancel notifier; and a `LOGIN_WAIT` sleep.
6. Results: `Connected` logs "Connected: <dns name or name> (<ips>) in <tailnet>" (or "Connected."), plus, with `exit_node`, that the exit node must be approved at `ADMIN_MACHINES` (this server > Edit route settings); `NeedsApproval` succeeds with a note that this tailnet approves new machines by hand at `ADMIN_MACHINES`; `CliExit`/`CliError` fail; `Cancelled` logs "Stopped: another login was started, or Log out was clicked."; `TimedOut` logs "Nobody logged in within 15 minutes. Click Log in again for a new link."
7. On success without `exit_node`, `release_forwarding` runs.
8. When the login did not work and the server is still logged out, a forwarding file this login wrote is removed again.

### `prepare_login`

Ensures tailscaled is running (`ensure_daemon`), that the server is not logged in yet (else the login stops here, via `refuse_login_in`), and that forwarding is in place for an exit node (`ensure_forwarding`). Right after tailscaled starts it is briefly `NoState`, so status is re-read up to 10 times, 500 ms apart, until the state is something else. No answer at all is `Conflict("tailscaled does not answer")`. Returns the `tailscale status --json` value.

### `logged_in`

Polls status every 2 s and resolves once tailscaled is logged in: `Running` gives `Connected`, `NeedsMachineAuth` (waiting for an admin to approve the machine) gives `NeedsApproval`.

### `cancel_login`

Stops a login still waiting for its link: notifies its cancel handle, then waits (up to 100 x 100 ms) until `LOGIN` no longer names that task, i.e. its task ended, so two `tailscale up` never run at the same time. Returns whether there was a login to stop.

### `up_args`

`tailscale up` arguments for a login: `up --reset --timeout=900s`, the option flags, `--force-reauth` when reauthenticating, and `--auth-key=file:<path>` with a key. `--reset` makes the options the whole configuration, which avoids tailscale's "requires mentioning all non-default flags" error.

### `option_flags`

The panel's options as flags: `--hostname=` (see below), `--ssh=`, `--accept-routes=`, `--accept-dns=`, `--advertise-exit-node=`. `up --reset` leaves an empty hostname out (reset means the server's own name); `set` (`hostname_always`) passes it empty for the same effect, so clearing it takes effect.

### `LinkWatcher`

Picks the login link out of `tailscale up`'s output: the `https://` line (no whitespace inside) that follows the line `To authenticate, visit:`, with a blank line between them (blank lines do not disarm it). Any other non-blank line disarms it, so the later "To approve your machine, visit (as admin):" link is not taken.

### `write_key_file`

Writes the key plus a newline to a temp file named `tailscale-authkey-*` in `/run/vps-panel` (RAM) when that directory exists, else the default temp dir. Mode is 0600 by default (tempfile), so only root can read it.

### `check_hostname`

Empty stays empty (meaning the server's own hostname). Otherwise one DNS label, which is what MagicDNS turns it into anyway: at most 63 characters, ASCII letters, digits and hyphens, not starting or ending with a hyphen. Error text: "The name on the tailnet takes letters, digits and hyphens (no dots or spaces), 63 characters at most."

### `check_auth_key`

`None` means log in with a link. The key never reaches a command line, so this only catches a bad paste (two lines, a space, a truncated key): trimmed length 16 to 512, all ASCII graphic characters. Error text names the expected form `tskey-auth-...`.

### `settings`

Validates the hostname, requires state `Running`, `Starting`, `Stopped` or `NeedsMachineAuth` (else `Conflict("log this server in to Tailscale first")`), ensures forwarding when `exit_node`, runs `tailscale set` with every option flag (hostname always), and releases forwarding when `exit_node` is off.

### `connect`

Starts tailscaled if needed and, when it was disconnected (`Stopped`), brings it back up with every setting as it was (a bare `tailscale up`). `Running`/`Starting` reports "Already connected."; any other state "tailscaled is running. Log in to connect."

### `disconnect`

`tailscale down`.

### `logout`

Logs out, and cancels a login still waiting for its link first ("Stopped the login that was waiting."). Then `tailscale logout`. tailscaled keeps an unused login link through `tailscale logout`, and whoever opens it can still add this server to their tailnet. The link only lives in tailscaled's memory, so a restart ends it; nothing is connected at this point, so nothing is cut off. So when status still shows an `AuthURL`, the handler runs `systemctl restart <daemon_unit>` (logged as "the unused login link stops working"). The unit comes from `daemon_unit` because the snap's unit has another name: restarting `tailscaled` there failed the logout that had just worked, and the link stayed valid.

The forwarding file goes too (`remove_forwarding`), as it does when Tailscale is uninstalled.

### `ensure_daemon`

tailscaled answering is what counts: a hand install may run it under another unit, or none. Only a silent one gets its unit started (`systemctl enable --now <daemon_unit>`), then status is polled up to 20 x 500 ms; still silent is `Conflict("tailscaled started but does not answer; see its log under Logs")`.

### `ensure_forwarding`

Writes `FORWARDING_CONF` (mode `0644`) when its content differs from `FORWARDING`, then always runs `sysctl -e -p <FORWARDING_CONF>`, also when the file was already there, because the running value may have been reset. `-e`: a kernel booted with `ipv6.disable=1` has no `net.ipv6` keys; without `-e` sysctl exited 1 and the exit node could not be turned on at all.

### `release_forwarding`

Removes the forwarding file once nothing is advertised any more (read from `tailscale debug prefs`; routes added by hand keep it; unreadable prefs keep it too). The running values are left as they are: Docker and others turn forwarding on too, and switching it off under them would cut their traffic. Without the file forwarding is off after the next reboot, unless something else sets it; the step text says so.

### `run_cli`

Runs `tailscale <args>` for an endpoint with `CLI_TIMEOUT`. The command and its non-blank output lines (stdout then stderr, right-trimmed) go into `steps`. A non-zero exit becomes the `Conflict` error the panel shows, in tailscale's own words (or "tailscale <cmd> exited with code N" with no output). `NotFound` becomes `Conflict("Tailscale is not installed")`.

### `CliOut`, `tailscale`

`tailscale <args>` with a time limit: stdin null, output captured, `kill_on_drop`, so the child is killed past the limit (`TimedOut` error "did not answer within N s"). An error of kind `NotFound` means Tailscale is not installed (no CLI found).

### `read_status`

`tailscale status --json` parsed, or `None`.

### `installed`

Installed, whichever way: the package (`tailscale` in `/usr/bin` and the `tailscaled` unit), the official install script (the same package), the static binaries copied in by hand, or the snap. True when `cli_path` finds the command or the `tailscaled` unit exists. The quick-install card uses this, so a server set up over SSH shows Tailscale as installed.

### `cli_path`, `find_executable`, `is_executable`

Where the `tailscale` command is: the agent's `PATH`, then the places a hand install puts it: `/usr/local/sbin`, `/usr/local/bin` (the static binaries), `/usr/sbin`, `/usr/bin`, `/snap/bin` (which a systemd service's PATH does not include). A candidate counts only as a regular file with an exec bit (unix); off unix any file.

### `daemon_unit`

tailscaled's unit: `tailscaled` (the package's) or `snap.tailscale.tailscaled` (the snap's), the first that exists; `tailscaled` by default.

### `unit_exists`

`systemctl status <unit>` exits 4 for a unit it does not know and 0 to 3 otherwise; 5 s timeout.

### `is_active`

`systemctl is-active <unit>` stdout, `unknown` when empty, failed or past 5 s.

### Tests

- `apt_release_reads_ubuntu_debian_and_derivatives`: Ubuntu, Debian, Mint (as Ubuntu noble); Fedora and a missing codename are `None`; a codename with a space (`noble main`) is refused: nothing may break out of the URL or the apt line.
- `sources_list_matches_tailscales_file`: exact file text.
- `pgp_key_check`: old and new packet headers pass; an HTML 404 page, an ASCII-armored key and a too-short body fail.
- `link_is_the_line_after_to_authenticate`: only the login link is found, not the admin approval link.
- `hostname_and_key_checks`.
- `up_and_set_arguments`: exact `up` argv with a key file; hostname and `--force-reauth` included when set; no `--auth-key` without a key; `set` always names the hostname (`--hostname=` first), so clearing it takes effect.
- `status_json_becomes_the_dialog_shape`: version shortened, empty `AuthURL` is `None`, user from `User`, MagicDNS dot stripped, peers online first, `last_seen` only for offline peers.
- `logged_out_status_has_a_link_and_no_node`: placeholder `Self` gives no node.
- `prefs_json`: exit node and hand routes split; null routes handled.
- `login_is_refused_once_logged_in`.
- `finds_a_hand_installed_cli_by_its_exec_bit` (unix): a file of that name without the exec bit is not the command.
- `tracker` helper: a `TaskTracker` on a throwaway `panel.db` with the `tasks` table. `finished` waits up to 30 s for a terminal status.
- `installs_and_hands_out_a_login_link`: `#[ignore = "root only: installs Tailscale on this machine (apt) and starts a login without finishing it; purge it afterwards"]`. Installs, checks the files, checks `installed()` (what the quick-install card sees), that `settings` refuses before login, that a login produces a `https://login.tailscale.com/` link within 30 s, printed by the CLI and captured in `LOGIN`, and that the hostname pref was applied. Logging in again stops the first login (its log says "another login") and the new one gets a link too. Log out stops the waiting login, clears `LOGIN` and the shown link, and tailscaled itself no longer holds the link either. Connect while logged out is exercised. Finally the exit node's forwarding file is written and then removed again.

## `agent/src/handlers/tasks.rs`

The `/tasks` routes: list, get one, and the SSE stream of one task's log.

### `list`, `get`

`TaskTracker::list` and `TaskTracker::get` as JSON; an unknown id is 404.

### `stream`

A live task: snapshot plus following the broadcast channel (`TaskTracker::subscribe`). A finished task: its handle was evicted from the live map by `finish()`, so the handler falls back to the persisted DB row (`get`) and replays it. Why the fallback matters: the panel's `EventSource` always connects late (it only mounts after the spawning action returns, and that action itself waits on a revalidate), so a fast task is routinely already finished by the time the stream request arrives; without the fallback that was a 404 and the UI sat on "pending" forever. Keep-alive every 15 s.

### `make_stream`

Emits every snapshot log line as a `line` event. Then:

- No receiver (replay of a task with no live producer): nothing more will ever arrive, so it emits a terminal `done` event with the snapshot status and ends. The DB status is always terminal here: `finish()` and `Drop` persist the final status before evicting from the live map, and rows interrupted in a previous agent boot are swept to failed at startup (`sweep_interrupted`).
- Live: a `status` event with the snapshot status, then `line`, `status` and `done` events as they come; `done` ends the stream.
- `RecvError::Lagged`: more lines than the channel holds arrived before this stream took them, and the ones in between are gone. It used to carry on with a gap nobody could see. Now it emits an `error` event with data `lagged` and ends; the panel answers an `error` event by polling `GET /tasks/:id`, which has every line the log keeps.
- `Closed`: ends.

## `agent/src/handlers/terminal.rs`

Shell command execution behind the panel's `/terminal` page.

### What this is, plainly

Arbitrary command execution as root. There is no allowlist and no path jail, because there could not be a meaningful one: `cat /etc/shadow` is just a command, and anything that blocked it would also block the legitimate reason someone opened a terminal. Filtering here would be theatre.

The controls that are real:

- Admin-only, enforced by the panel before the request ever reaches the socket, on top of the socket's own bearer token.
- Audited: the panel writes every command to `audit_log` before running it, so the record survives even if the command takes the box down.
- Bounded: every run has a hard timeout, and the child is put in its own process group so a disconnect or timeout kills the whole tree, not just the `bash` that spawned it.

### One-shot, not a session

Each request is an independent `bash -lc`. Nothing persists between commands: no shell variables, no `cd`, no interactive TUIs (`vim`, `top`). That is deliberate: the panel's working directory comes from the file tree on the left, so a shell that could `cd` out from under it would desync the two. A persistent PTY would need a WebSocket, which Next.js route handlers cannot upgrade.

### `ExecReq`

- `cwd`: absolute working directory; must exist.
- `command`.
- `timeout_secs`: wall-clock limit, clamped to `[1, MAX_TIMEOUT_SECS]`; default `DEFAULT_TIMEOUT_SECS`.
- `run_as`: run the command as this Linux user instead of root. It exists because running an app's own tooling as root is a quiet footgun: `npm run build`, a migration that regenerates a client, or anything else writing into `/srv/apps/<app>` leaves root-owned files that the service (which runs as `apps` with `ProtectSystem=strict`) then cannot write. The deploy path already drops to `apps` for exactly this reason (`apps::run_npm`); this lets the terminal match it. Empty or `root` means root.
- `env_files`: env files whose variables the command gets, in order. Missing ones are skipped rather than failing the run. The agent reads them as data, no shell runs their lines (`load_env_files`): an app's own `/etc/vps-panel/apps/<app>.env` the way systemd or docker reads it, a project's `.env` as a dotenv file. The agent reads them because the `apps` user cannot open `/etc/vps-panel/apps/`. A command run as root gets only `/etc/vps-panel/apps/<app>.env`: a file an app can write is not used for root.

### Constants

`DEFAULT_TIMEOUT_SECS` 120, `MAX_TIMEOUT_SECS` 1800. `MAX_LINE_BYTES` 64 KiB: cap on a single output line, so a command that prints a 500 MB line (a minified bundle, a binary catted by accident) is not buffered whole. `MAX_LINES` 20,000: cap on lines forwarded per run, so `find /` cannot stream forever into the browser; the process is killed when it trips.

### `Frame`

One NDJSON frame. The client reads the response body as a stream and parses a frame per line: `{"t":"out","d":...}`, `{"t":"err","d":...}`, `{"t":"exit","code":N}`, and `{"t":"notice","d":...}`. `encode` appends the newline.

### `ProcessGroup`, `kill_group`

Kills a process GROUP when dropped (or on `kill`). `bash -lc "sleep 100"` makes `sleep` a child of bash, so killing bash alone orphans it. The child is spawned into its own process group (`process_group(0)` in `exec`), and this signals the whole group with `SIGKILL` via `killpg`, which is what makes "client closed the tab" and "timed out" actually stop the work rather than just stop watching it. An `ESRCH` error is ignored: it just means the group already exited, the common case on a clean run. No-op off unix.

### `shell_quote`

Single-quotes a string for safe interpolation into a shell script (`'` becomes `'\''`).

### `is_valid_username`

Linux naming: 1 to 32 characters, starts with a lowercase letter or `_`, then lowercase letters, digits, `_`, `-`.

### `home_of`

The home directory of `user` via `getpwnam`, or `Invalid("no such user: ...")`: a far more useful failure than a shell error 200 lines later. Off unix it returns `/root`.

### `build_script`

Assembles the shell script for one run. Everything is composed into a single `bash -lc` script rather than nested argv.

- The variables arrive as one block of quoted `export` lines in `VPS_PANEL_APP_ENV` (`ENV_VAR`); the shell that runs the command evaluates and unsets it first, so a login shell's profile does not change them.
- Without `run_as` the command follows as is.
- With `run_as` the last line is `exec runuser -u '<user>' -p -- env HOME='<home>' bash -lc '<load the variables; umask 022; command>'`. `-p` preserves the environment; `HOME` is then set explicitly so npm/pip/cargo caches land in the target user's home instead of `/root`, which they could not write anyway. `umask 022` mirrors what the deploy path uses so file modes stay consistent.

### `exec`

1. An empty command is `Invalid`.
2. `cwd` is canonicalized and must be a directory. There is no jail here on purpose (see above); this only resolves the directory and proves it exists, so a typoed cwd fails with a clear error instead of silently running somewhere else.
3. The timeout is clamped.
4. `run_as` is resolved up front (name validated, home looked up) so an unknown user fails cleanly here rather than as a confusing shell error mid-stream.
5. Env files that are not there are skipped silently: an app with no `.env.local` is normal, and failing the whole run over it would be useless. One that is not used (a project file for a root command, more than `MAX_ENV_BYTES` = 96 KiB together, not readable) is named in a notice "env not loaded".
6. A preamble of notices ("running as <user>", "loaded env: <files>") is echoed back so the operator can see what the command actually ran with. "It worked in my shell" is usually an env difference, and this makes the difference visible instead of guessable.
7. The command: `bash -lc <script>` in `cwd`, stdin `/dev/null` (not a pipe: a command that reads stdin gets EOF and exits instead of hanging until the timeout), stdout and stderr piped, `HOME=/root`, `USER=root`, `TERM=dumb` (nothing here can interpret escape codes, and `TERM=dumb` stops tools from emitting them or trying to open a pager), `PAGER=cat`, `GIT_PAGER=cat`, `DEBIAN_FRONTEND=noninteractive`, `kill_on_drop`.
8. When the command runs as another user, every name in `crate::exec::AGENT_SECRET_ENV` is removed from its environment: `runuser -p` hands it this whole environment, and it is an app's own build or migration script. The app's variables are loaded after that, so an app's own `JWT_SECRET` still arrives. Root can read them anyway, so root runs keep them.
9. On unix the child goes into its own process group (`process_group(0)`; pgid 0 means "use my own pid"), so `killpg` reaches the whole tree. This replaced a `pre_exec(setsid)` closure: `process_group` is a safe `setpgid` that tokio performs itself, so none of the agent's code has to run in the window between fork and exec, where almost nothing is legal.
10. A supervisor task drains both pipes to completion (one `pump` each, through a channel of 256 frames), THEN reaps the child and sends the exit frame, so the exit frame is always last. No exit code means it died on a signal, which is what the agent's own timeout and disconnect kills look like; it is reported as `-1`.
11. The response stream owns the `ProcessGroup` (moved into the generator, not borrowed): when the response body is dropped (client closed the tab, navigated away, hit Stop) it drops with it and the process group dies. It yields the preamble, then frames until the exit frame. After `MAX_LINES` forwarded frames it kills the group and yields the notice "stopped after 20000 lines of output - process killed" and `exit -1`. If the channel closes without an exit frame, the supervisor task itself died: it reports `exit -1` rather than hanging. On the deadline it kills the group and yields "timed out after <N>s - process killed" and `exit -1`. (The source strings use an em dash where this doc writes `-`.)
12. Headers: `Content-Type: application/x-ndjson`, `Cache-Control: no-store`, and `X-Accel-Buffering: no`, because nginx buffers proxied responses by default, which would hold output back until the command finished and defeat the whole point.

### `pump`

Forwards one pipe, a line at a time, as `Out` or `Err` frames. Hand-rolled rather than `BufRead::split(b'\n')` because that buffers a whole segment before handing it over: catting a large binary, or any output with no newline in it, would be accumulated in full first. This flushes at `MAX_LINE_BYTES` whether or not a newline has shown up (suffix ` …[line truncated]`), so the agent's memory is bounded by that constant no matter what the command emits. A trailing `\r` is stripped so CRLF output from Windows-style tools leaves no artefacts. Each read copies in bulk up to the next newline (or the cap) and consumes that much in one go; scanning byte by byte would cost an await per byte across megabytes of output. An empty buffer means EOF. A send error means the client is gone, so reading stops. Trailing output with no final newline is still sent.

### Tests

- `frames_are_one_json_object_per_line`: exact encodings.
- `frame_payloads_are_json_escaped`: command output is arbitrary bytes; a newline or quote inside it must not be able to forge a second frame.
- `shell_metacharacters_in_paths_and_users_are_quoted`: a value or name with a quote in it must not be able to end its quoting and become its own command.
- `usernames_are_validated_against_linux_naming`.
- `timeout_is_clamped_to_a_sane_window`.

## `agent/src/ipc/tasks.rs`

The task tracker: long-running operations with a live log, broadcast to SSE watchers and persisted in the `tasks` table of `panel.db`.

### `TaskStatus`, `TaskState`, `TaskEvent`

`TaskStatus` is `pending`, `running`, `succeeded`, `failed` (lowercase in JSON and the DB; an unknown stored value parses as `Pending`). `TaskEvent` is the broadcast payload, tagged `event`: `line`, `status`, `done`.

### `LiveTask`

A task in memory: state, `BoundedLog`, broadcast sender, and:

- `last_flush`: when the log was last written to `panel.db` (see `TaskHandle::log`).
- `saved`: `log.pushed` as of the last write that reached `panel.db`; a log with nothing new since then is not written again.

### Log limits

- `LOG_MAX_LINE_BYTES` 4 KiB: one line of a task log is cut after this many bytes (a minified bundle, or a progress bar printed as one line).
- `LOG_HEAD_LINES` 1,000 / `LOG_HEAD_BYTES` 256 KiB and `LOG_TAIL_LINES` 5,000 / `LOG_TAIL_BYTES` 1 MiB: a task log keeps its beginning (the command, the environment, the first steps) and its end (the error), and leaves out the middle of a long one. History: every line used to be kept for the life of the task and written to `panel.db` again every `LOG_FLUSH_INTERVAL`, so a chatty build held hundreds of megabytes and rewrote them every two seconds.

### `BoundedLog`

The lines of one task's log, within the limits above. Fields: `head` and `head_bytes`; `head_full`, set once the head is full (then every later line goes to the tail, even a short one); `tail` and `tail_bytes`; `omitted`, lines dropped between the head and the tail; `pushed`, lines ever pushed.

- `push`: into the head while under both head limits, else into the tail (the first line that does not fit sets `head_full`), dropping from the tail's front while it exceeds the line limit, or the byte limit as long as more than one line is left (a single over-size line is kept), counting each drop in `omitted`.
- `lines`: the log as it is stored and replayed: the head, then (when some are missing) the line `[... N lines left out here: a long log keeps its beginning and its end ...]`, then the tail.
- `blob`: `lines` joined by `\n`.
- `last(n)`: the last `n` real lines (head and tail, without the marker), for failure notifications.

### `cap_line`

`line` cut to `LOG_MAX_LINE_BYTES` (moved back to a UTF-8 character boundary), with ` [... N more bytes]` saying how much is missing.

### `LOG_FLUSH_INTERVAL`, `TASK_RETENTION_DAYS`

`LOG_FLUSH_INTERVAL` is 2 s: how often a running task's log is saved to `panel.db`. Without it the log existed only in memory until `finish()`, so a task killed mid-run (a panel self-update restarts the agent part-way through) lost every line. `TASK_RETENTION_DAYS` is 30: how long finished tasks and their logs are kept.

### `TaskTracker::create`

New UUID, broadcast channel of 256 events, row inserted as `pending` with an empty `log_blob` (`INSERT OR REPLACE`; a failure is only a warning), entry put in the live map. Returns the `TaskHandle`.

### `TaskTracker::get`

A live task's state with `log` from `BoundedLog::lines`, else the stored row, else `None`.

### `TaskTracker::subscribe`

The log so far and every line from here on. The snapshot is what `get` and the stored row hold (`BoundedLog::lines`); the lines that follow are the ones `log` keeps, cut the same way (`cap_line`). Only for live tasks.

### `TaskTracker::create_alone`

Creates a task only when no live task's kind starts with one of the given prefixes, else a `Conflict`. The look and the creation happen under one lock, so of two requests that arrive together only one starts. Used by backups, restores, server snapshots, SQL imports and transfers; their handlers still check earlier for a message that names what is running. Test: `of_two_tasks_that_exclude_each_other_only_one_starts`.

### Lookup helpers

- `live_task_id(kind)`: the id of a still-running task of exactly this kind.
- `any_live_with_prefix(prefix)`: true when a still-running task's kind starts with `prefix`. A cheap mutual-exclusion check for operations that must not overlap (e.g. two concurrent SQL-dump imports racing each other's DROP/CREATE).
- `live_kinds()`: kinds of every task still running in this agent.
- `any_live_kind(kind)`: exact kind match, for names where a prefix would also match a longer sibling (`apps.update:shop` vs `apps.update:shop-test`).

### `TaskTracker::unfinished_self_updates`

Self-update tasks (`kind LIKE 'system:self-update%'`) a previous agent left `pending`/`running`. `update.sh` restarts the agent part-way through, so their outcome is settled by `system::finalize_self_update` once `update.sh` itself has exited.

### `TaskTracker::finalize_persisted`

Settles a task that is no longer live in this agent: sets status (`succeeded`/`failed`) and `finished_at`, and appends `appended` to the log saved so far (`log_blob || ?`).

### `TaskTracker::log_live`

A line for a live task's log from outside its handle: the Update all queue notes an app that joins it while its worker waits on an update. Watchers get the line at once (capped like any line); `panel.db` gets it with the handle's next write.

### `TaskTracker::list`

The newest 200 tasks without their logs (`''` as `log_blob`); `GET /tasks/:id` has the log. Shipping every row's full build log made this response megabytes.

### `TaskTracker::prune_old`

Deletes finished tasks (status not `pending`/`running`) started more than `TASK_RETENTION_DAYS` ago, logging how many. Each row keeps its whole log (full npm/cargo build output), so `panel.db` grew with every deploy and never shrank. Run daily from `main.rs`.

### `TaskTracker::sweep_interrupted`

Reconciles rows left `pending`/`running` by a previous agent process: the in-memory `TaskHandle` that tracked them is gone, so they would otherwise stay "running" forever in the panel UI. What the code does now: every such row whose kind is NOT `system:self-update%` is marked `failed` with `finished_at` now and `\n[interrupted by agent restart]` appended to its log; the agent died or was force-restarted mid-task, its outcome cannot be known, so the conservative answer is picked. Self-updates are left alone: `update.sh` restarts the agent on purpose and keeps running, so they are settled from its exit code by `system::finalize_self_update`, not assumed to succeed. Idempotent: re-running on a clean DB is a no-op.

Stale history in the old doc comment (no longer true of the code, kept so the reasoning is not lost): self-update tasks used to be marked `succeeded` here, on the argument that bouncing the agent is the point of the self-update flow, so reaching the next boot was the success condition (a failed build would have called `task.finish(false)` and never issued the restart), with the accepted false positive of a hard OOM kill mid-build being marked succeeded (acceptable, because the operator re-runs it). The comment in `main.rs::serve` above the call still described that old behaviour.

### `TaskHandle::start`

Sets `running`, broadcasts a `status` event, and updates the row.

### `TaskHandle::log`

A message of several lines (an error with its hint, a command's stderr) becomes that many log lines: it is stored joined by newlines and read back split on them anyway, and the limits then apply to each line, not to the message as a whole. Each part is capped, broadcast and pushed. When `LOG_FLUSH_INTERVAL` has passed, the blob is written to the row, outside the task lock, so a slow write does not stall log producers; on success `saved` is raised to the pushed count of that blob.

### `TaskHandle::finish`, `NOTIFY_TAIL_LINES`, `unsaved_log`, `TaskTracker::settle`

`finish` sets the final status and `finished_at`, broadcasts `done`, notifies (`notify::task_succeeded`, or `notify::task_failed` with the last `NOTIFY_TAIL_LINES` = 15 log lines), stores the final status with `settle`, then removes the task from the live map (in that order, so a replay after eviction always finds a terminal row). When `panel.db` cannot be written just then (a full disk), the end of the task waits in `unsettled` and is written again after 1 s, then in growing steps up to a minute; until then `get` and `list` answer from there. `unsaved_log` returns the log to store, or `None` when `panel.db` already has every line of it (`saved == pushed`); `settle` then updates only status and `finished_at`.

### `Drop for TaskHandle`

A handle dropped without `finish` (a panic, an early return) marks the task `failed` the same way: `done` broadcast, `task_failed` notification, `settle`, eviction. Skipped when already finished.

### `row_to_state`

Row to `TaskState`; unparsable `started_at` becomes now; the blob is split on `\n`, an empty blob is an empty log.

### Tests

- `tracker` helper: a `TaskTracker` on a throwaway `panel.db`. `flush_due` makes the next `log` call write the log to `panel.db`.
- `a_long_log_keeps_its_beginning_and_its_end`: head, marker with the exact omitted count, tail. A stream that connects now replays the same lines, and so does the stored row once the task has ended.
- `a_short_log_is_kept_whole`.
- `the_bytes_a_log_holds_are_bounded_too`: 20,000 full-size lines stay within head plus tail bytes, and every line is accounted for (kept or omitted).
- `one_line_is_cut_the_same_in_the_stream_and_in_the_stored_log`: a multi-line message becomes separate lines; `é` is two bytes, so the cut must not land inside one; streamed, live and stored logs agree.
- `a_log_with_nothing_new_is_not_written_again`: after a flush, `finish` with nothing logged since leaves the row's log untouched; a line after the last write is stored when the task ends.
- `a_running_task_is_found_by_its_kind`: exact kind, not a longer sibling.

## `agent/src/main.rs`

The agent binary's entry point. Subcommands: none or `serve` runs the agent; `admin-reset` and `access-reset` are root recovery tools; anything else exits 2.

### `serve`

Order at startup:

1. Tracing (`RUST_LOG`, default `info`), `Config::from_env`, open `panel.db`, `notify::init(panel_host)`, `ensure_agent_schema`.
2. Connect MariaDB, create the `TaskTracker`.
3. `notify::interrupted_tasks` BEFORE `tasks.sweep_interrupted()`: it tells the notification channels about the tasks the sweep is about to mark failed, since nothing else reports them. The sweep reconciles task rows left `pending`/`running` by a previous agent process (see `TaskTracker::sweep_interrupted` for what it does today; the comment here still said self-updates resolve to `succeeded` because reaching this boot is the success condition, which the code no longer does: they are left for `finalize_self_update`). Everything else resolves to `failed`, since the outcome of an interrupted task cannot be known.
4. Build the router with the `auth::bearer_auth` middleware.
5. Background work and boot-time fixes, in this order:
   - `handlers::ssl::renewal_loop`.
   - `handlers::system::finalize_self_update`: settles a panel self-update that restarted this agent part-way through.
   - `handlers::files::ensure_drive_dir()` (awaited): backfills `/srv/drive` on boxes installed before the Drive root existed.
   - `handlers::apps::ensure_app_unit_defaults()` (awaited): also makes `/srv/apps` root's own and moves repository logins out of the shared Git copies.
   - `handlers::apps::recover_interrupted_builds`: an install or build the last agent was stopped in the middle of.
   - `handlers::nginx::ensure_http_defaults()` (awaited): server names longer than 46 characters fail `nginx -t` without it.
   - `handlers::quick_install::ensure_roundcube_managesieve`: webmail filters and Out of Office; spawned so a slow docker cannot hold up the socket.
   - `handlers::ipv6::migrate_at_startup`: runs once; a server that publishes IPv6 today keeps giving new domains IPv6.
   - `handlers::mail_ip::ensure_at_startup`: outgoing mail uses IPv6 only from the published address, else IPv4 only.
   - `handlers::mail::backfill_postmasters`.
   - `handlers::panel_access::ensure_file()` (awaited, failure only warned): the panel vhost includes the access allowlist file, and `nginx -t` fails without it.
   - `handlers::privacy::ensure_at_startup`: Settings > Privacy, log format and log retention as stored.
   - `snapshot::export::startup_cleanup`: a server snapshot the last agent died writing; its half-written file and staging are removed, and the containers it paused run again.
   - `handlers::files::purge_loop`: collects `/files` trash entries past their 30-day retention.
   - `backup_schedule::schedule_loop`: starts automatic backups when they are on, and reports when none finished in time.
   - `backup_offsite::copy_loop`: copies the newest backup outside the server when that is set up.
   - `notify::agent_channel::outbox_loop`: delivers what waits for agent webhooks.
   - `notify::monitor_loop`: failed and stopped services, full disks, a stuck mail queue and the OOM killer, for `/notifications`.
   - A loop running `tasks.prune_old()` every 86,400 s (daily): task rows keep whole build logs, so they are dropped after the retention window.
6. `bind_and_serve`.

### `bind_and_serve`

Unix only (off unix it bails "vps-panel-agent only runs on unix targets"). Creates the socket's parent dir, removes a stale socket, binds, sets mode `0660`, and chowns the socket to the `vps-panel` group when `vps_panel_gid` is non-zero. Serves with `PeerCred` connect info (used by `auth::bearer_auth`).

### `ensure_agent_schema`

Creates the `tasks` table (`id` PK, `kind`, `status`, `started_at`, `finished_at`, `log_blob` default `''`) if missing. Then `ALTER TABLE notifications ADD COLUMN secret TEXT`, ignoring errors: `notifications.secret` holds a Telegram channel's bot token; the panel's migration adds it too, and this fails harmlessly when the column already exists or the panel has not created the table yet. Then `notify::ensure_schema` (the `notify_state` table: what the notifications have reported, so they report it once); a failure there is only a warning.

### `access_reset`

`vps-panel-agent access-reset`: lifts the panel access allowlist when it locks the operator out (e.g. a new home IP). Run as root on the server. Writes `panel_access::EMPTY_BODY` to `ACCESS_CONF`, runs `nginx -t` (fails with "fix nginx before reloading" if it fails), `systemctl reload nginx`, then deletes the `panel.access_allowlist` setting from `panel.db` (`PANEL_DB_PATH`, default `/var/lib/vps-panel/panel.db`).

### `admin_reset`

`vps-panel-agent admin-reset --email <address>`: reads the new password from stdin (all of it, trimmed), requires at least 12 characters, hashes it with Argon2 (default params, random salt) and calls `reset_password_rows` on `panel.db` (same path rule). Prints how many sessions were signed out.

### `reset_password_rows`

In one transaction: stores the new hash, clears two-factor (`totp_enabled = 0`, `totp_secret = NULL`) and revokes the user's live sessions (`revoked = 1`). Returns how many sessions were revoked. History: sessions used to be left alone, so whoever was signed in under the old password (the reason for many resets) stayed signed in until the session expired. An unknown email bails "no user found" and changes nothing. The panel creates `sessions` with the rest of its schema; a database from before that has none to revoke, so the revoke is skipped (0) when the table does not exist.

### Tests

- `a_password_reset_signs_the_user_out_everywhere`: both of the user's sessions revoked, another user's kept, hash replaced and TOTP off; an unknown address changes nothing (errors).
- `a_password_reset_works_before_the_panel_made_its_sessions_table`.

## `agent/src/nginx_template.rs`

Askama templates for nginx vhosts and the shared location blocks.

### `ACME_WEBROOT`

`/var/www/vps-panel-acme`: HTTP-01 challenge files, served by nginx for every vhost. Outside `/var/lib/vps-panel` on purpose: nginx (`www-data`) reaching the old path needed the `vps-panel` group, and that group can read the agent token and connect to the root agent's socket.

### `PEER_API_LOCATION`

My Networks: the `/api/peer/` location every server block that proxies to the panel carries, so the other servers in a network get past Settings > Panel access. Copies of the same block live in `scripts/nginx/panel.conf.template` and the `update.sh` backfill; change all three together. The block (whose own nginx `#` comments are part of the string) says: the other servers reach this panel here from any address, whatever Settings > Panel access allows; the panel checks each request's signature; only plain `/api/peer/<name>` and `/api/peer/<name>/<step>` paths pass (`$request_uri` must match `^/api/peer/[a-z]+(/[a-z]+)?(\?[A-Za-z0-9=&_-]*)?$`, else 404), so nothing else can be made to normalize into this location. `allow all`, `client_max_body_size 64k`, proxied to `127.0.0.1:10000` with the usual forwarding headers, HTTP/1.1, `proxy_read_timeout 60s`.

### `SNAPSHOT_PULL_LOCATION`

Server snapshots: another server pulls a snapshot with a one-time link (`/api/snapshot-pull/<id>`), from any address, past Settings > Panel access; the panel checks the link's secret. The block (its own nginx `#` comments are part of the string) has `allow all`; only that exact link path passes (`$request_uri` must match `^/api/snapshot-pull/[A-Za-z0-9_-]{22}$`, else 404), and only GET (and HEAD, which nginx's `limit_except GET` allows) and DELETE. The file is many gigabytes, so nothing is buffered (`proxy_buffering off`) and timeouts are long (`proxy_read_timeout 600s`, `proxy_send_timeout 3600s`); `client_max_body_size 1k`. Copies: `scripts/nginx/panel.conf.template` and the `update.sh` backfill.

### `TRANSFER_PULL_LOCATION`

Server transfers: the other server pulls the packed app at `/api/transfer-pull/<id>`, from any address, past Settings > Panel access; the panel checks the secret. The same rules and timeouts as `SNAPSHOT_PULL_LOCATION`, and the same copies.

### `panel_public_locations`

The locations other servers reach a panel's server blocks at, past the access list: My Networks, server snapshot pulls and transfer pulls (the three constants concatenated).

### `AppVhostTemplate`, `PanelVhostTemplate`, `SiteVhostTemplate`

Templates `app_vhost.conf`, `panel_vhost.conf`, `site_vhost.conf`, rendered without escaping.

- `PanelVhostTemplate::default_server`: port 80 as nginx's default server (see `system.rs::render_panel_vhost`, the one place this template is rendered).
- `PanelVhostTemplate::peer_location`: `panel_public_locations`.
- `SiteVhostTemplate::www_in_cert`: the certificate lists `www.<domain>`. Without it the www block is left out on 443, because it would answer with a certificate for another name.

### Tests

- `site` helper: a port-mode site for `example.com` on upstream 3000.
- `hsts_covers_the_vhosts_own_name_only`: HSTS is for the name that sent it. With `includeSubDomains`, one HTTPS site on `example.com` made browsers refuse every HTTP-only site or app on a subdomain of it for two years. Pins exactly one `add_header Strict-Transport-Security "max-age=63072000" always;` in site, app and panel vhosts, no `includeSubDomains`, and no HSTS on an HTTP-only site.
- `the_www_block_is_on_443_only_when_the_certificate_lists_www`: port 80 for `www.` is there whenever the redirect flag is; on 443 only when the certificate covers it (then the certificate appears twice); without coverage the apex 443 block is present and `www` on 80 redirects with `return 301 https://example.com$request_uri;`. No certificate in use at all: nothing on 443 whatever the flag says, and the redirect is `http://`. Without the flag no `www` server block.

## `agent/src/notify.rs`

`network.transfer_request` is in `EVENTS` and `PANEL_EVENTS` ([panel-transfer.md](panel-transfer.md)).

Operator notifications configured on `/notifications` (panel.db table `notifications`): email through the local Postfix, JSON webhooks (with `text` / `content` fields, so Slack and Discord webhooks work as is) and Telegram messages from the operator's own bot.

What is reported: failed tasks (`event_for_task`), tasks an agent restart cut short, and what `monitor_loop` finds every 5 minutes (failed units, required services stopped or disabled, full disks and inodes, mail stuck in the queue, the kernel's OOM killer), plus the background jobs that call in here (certificates close to expiry, the privacy settings, a panel update, outgoing mail settings). The panel raises the My Networks events through `/notifications/send`.

A condition is reported once when it starts and, for services, disks and the mail queue, once when it ends. What is reported is kept in `notify_state` (panel.db), so an agent restart (every panel update is one) does not report anything again. Delivery never holds up the caller: it runs in its own task, retries a channel that is briefly unreachable, and leaves its result on the channel's row for the Notifications page.

### Host: `HOST`, `init`, `ENV_PATH`, `env_value`, `host_and_base`, `host_now`, `host`

`init` stores the panel host the agent started with. `ENV_PATH` is the panel's `.env`, `/etc/vps-panel/.env`; `PANEL_HOST` and `COOKIE_SECURE` are read from it for each message, because the agent's own config is read once at start and names the old host after a hostname change until the agent restarts. `env_value` takes `KEY=value` (exact key, so `PANEL_HOSTNAME` is a different key), trimmed and unquoted, empty as absent.

`host_and_base` gives the name messages use for this server and the panel's base URL: the lowercased `PANEL_HOST` from `.env` (an IP address before a hostname is set), else the host the agent started with, else `vps-panel`. Scheme `https` once the panel has its certificate (`COOKIE_SECURE=1`) or when `.env` could not be read (empty), `http` before that.

### `EVENTS`

Every event that can be sent: `ssl.fail`, `backup.fail`, `deploy.fail`, `task.fail`, `service.fail`, `service.ok`, `disk.full`, `disk.ok`, `mail.fail`, `mail.ok`, `memory.oom`, `network.peer_down`, `network.peer_up`. `src/lib/notificationEvents.ts` offers the same ids on the Notifications page; the test `the_panel_lists_the_same_events` checks both lists match. `notify` debug-asserts that a message's event is listed (the test message uses event `test`, which only goes through `deliver`).

### `event_for_task`

The `/notifications` event a failed task of this kind reports as: `ssl.*`, `sites.ssl*`, `mail.ssl*` give `ssl.fail`; `backups.*` gives `backup.fail`; `apps.*` gives `deploy.fail`; anything else `task.fail`.

### `describe_task`

A task kind as an operator reads it, e.g. "Certificate renewal for example.com". Mapping: `ssl.issue:d` order, `ssl.renew:d` renewal, `sites.ssl:d` "Certificate for d", `mail.ssl:d` "Mail certificate for mail.d", `backups.run` "Backup", `backups.run:auto` "Automatic backup", `backups.restore:s` "Restore of snapshot s", `apps.create:a` "Deploy of the app a", `apps.update:a` "Update of the app a", `apps.update-all` "Update all apps", `apps.recover:a` "Putting back the last build of the app a", `system:self-update` "Panel update", `system:apt-upgrade` "System package upgrade", `db:import:<db>` "Database import into <db>", `quick-install:a` "Install of a", else "The task <kind>".

### `reported`

Tasks whose failure is not reported: `tailscale:up`, because a Tailscale login ends "failed" when it is cancelled, replaced by another or left unanswered for 15 minutes, and the operator who started it is watching it on the page; and the Update all queue task (`app_update_queue::QUEUE_TASK_KIND`), because each app it updates reports its own failure, and the queue sends one `deploy.fail` for the apps that failed before they had a task of their own (`unreported`).

### `retried_daily`

Task kinds a background loop starts again every day while they fail (the renewal loop): `ssl.renew:*` and `mail.ssl:*`. Reported once, until one of that kind succeeds. `reported_once` is these and automatic backups (`backups.run:auto`), whose cut-short runs are not reported either: they are tried again by themselves.

### `Message`

One notification, before it is put in a channel's shape.

- `event`.
- `subject`: what happened, in one line; what a lock screen shows.
- `body`: what it means and what to do, without log lines.
- `since`: when it happened, or was first seen.
- `look`: where in the panel to look, the page's name and its path.
- `detail`: raw lines (a task log, a unit's journal, Postfix's reasons) under a heading. They can hold email and IP addresses, so only email (sent from this server) and the channels that opted in get them. A detail of only whitespace is not set.

Builder methods `new`, `since`, `look`, `detail`.

### Rendering

- `fmt_time`: `%Y-%m-%d %H:%M UTC`. `panel_url`: base URL plus path.
- `subject_line`: `[host] subject` on one line (CR/LF become spaces, at most 200 characters of subject).
- `body_head`: the body, then the facts every message carries (`Server:`, `When:`, `In the panel: <page>, <url>`), and, when there is detail but the channel does not get it, the line "Log lines are left out on this channel; the panel has them."
- `render_text`: `body_head` plus `<heading>:` and the detail lines when `with_detail`.
- `fit`: `head` and as many of the LAST detail lines as fit in `max` (as `measure` counts), because the end of a log is where the error is. If the whole thing fits it is used as is; otherwise the heading becomes `<heading> (the last ones):`. If not even one line fits, the last line is cut with `cut_end`. If not even the prefix fits, the head itself is cut.
- `cut_end`: `s` cut to `max` and marked with ` [...]` when it was.
- `TELEGRAM_MAX` 4000: Telegram counts a message's 4096 characters in UTF-16 units (an emoji is two), so `telegram_text` fits with `utf16_len`. Plain text (no `parse_mode`), so nothing in it needs escaping. Text: subject line, blank line, body head, detail when the channel takes it.
- `WEBHOOK_TEXT_MAX` 1900: Discord rejects content over 2000 characters. `webhook_payload` is JSON with `event`, `host`, `subject`, `message` (full `render_text`, not cut), `since` (RFC 3339), `link` (panel URL or null), and `text` and `content` (the fitted text, by bytes), which Slack and Discord read.
- `encode_header`: a header value as RFC 2047 encoded words (`=?UTF-8?B?...?=`, chunks of at most 45 bytes, folded with `\n `) when it is not plain printable ASCII.
- `EMAIL_LINE_MAX` 900: a line of an email body stays under SMTP's 998 octets; longer lines are cut with ` [...]`.
- `email_text`: the message as `sendmail -t` reads it: `From: "<host>" <from>` when a sender is set, `To`, encoded `Subject`, MIME UTF-8 8bit plain text, `Auto-Submitted: auto-generated` (so out-of-office replies and the like are not sent back to an automatic message, RFC 3834), `X-Panel-Event`, then `render_text` with detail.

### `Channel`

One row of `notifications`. `id` is `None` for a test of a channel that is not saved. `secret` is a Telegram channel's bot token or an agent webhook's secret. `log_lines`: the channel gets log lines. `with_detail`: email always does (it is sent from this server, where the logs are kept), others only with `log_lines`.

### `subscribes`

An empty event list (also one of only commas and spaces) subscribes to everything, including events added by later versions; otherwise exact membership.

### `read_channels`

Reads all channels or one by id. `log_lines` comes with the panel's migration; until the panel has run it the query without that column is used and every channel gets log lines, as before. A NULL `log_lines` also means yes.

### `is_plain_address`, `email_from`

`is_plain_address`: contains `@` and none of `,`, space, `<`, `>`, `"`, CR, LF. `email_from` reads the setting `notifications.email_from`: the mailbox notification email is sent as (From header and envelope sender), so the tenant domain's SPF and DKIM cover it and bounces land in that mailbox. Unset, Postfix sends as `root@<myhostname>`: no SPF record covers that name and its bounces are lost.

### `is_bot_token`, `is_chat_id`

Bot token: `<digits>:<key>`, the form @BotFather hands out, key at least 20 characters of ASCII alphanumerics, `_`, `-`. Chat id: a numeric Telegram user ID, negative for a group, 1 to 20 digits.

### `check_channel`

Why a channel cannot be sent to as configured. The target must be non-empty and have no CR/LF. Email: a plain address. Telegram: a valid bot token and chat id. Webhook: `http://` or `https://`, and no control characters at all, because the URL is written into a curl config file, one option per line, and a line break in it would start a second option. Agent: `agent_channel::check`. Unknown channel types are refused.

### `Fail`, `Attempt`

`Fail` is a delivery that did not work. `retry`: worth another try after at least this long (the far end was unreachable or busy); `None` when trying again cannot help (a refused token, a wrong address, a redirect). `transient` sets zero, i.e. use the schedule's own wait. `Attempt` is delivered, with a note when the message is not on its way yet.

### Retry constants

`RETRY_DELAYS` 30 s and 300 s: the waits between tries of one delivery, three tries in about 6 minutes. `RETRY_MAX` 600 s: the longest a channel's own "retry after" is waited for. `ATTEMPT_TIMEOUT` 60 s: one try at most; past it the attempt is transient "no answer within 60 s".

### `curl_transient`, `exec_fail`

curl exit codes for a network that did not get through: 5 and 6 (resolve), 7 (connect), 28 (timeout), 35 (TLS handshake), 52 (empty reply), 55 (send), 56 (receive). `exec_fail` makes any other curl exit permanent; every other subprocess or error is transient.

### `attempt`

Checks the channel (a bad config is permanent) and sends by type under `ATTEMPT_TIMEOUT`.

### `send_email`

`sendmail -t -oi` with the message on stdin, plus `-f <from>` when set. Email success means Postfix took the message; it delivers (and retries) on its own. With Postfix stopped, `sendmail` still leaves the message in its queue (maildrop), where it waits until Postfix runs again; `postfix status` failing turns that into the note "handed to Postfix, which is not running: it goes out once Postfix runs again".

### `send_telegram`, `telegram_answer`

The payload is `chat_id`, `text`, `disable_web_page_preview: true`. The bot token is part of the URL, so the whole request reaches curl as a config on stdin (`curl -sS -m 15 -K -`): argv shows in every user's process list. No `-f`: a refusal comes back as `{"ok":false,"description":...}`, and "chat not found" (the user never pressed Start in the bot) is worth showing as is. `telegram_answer`: `ok: true` is delivered; error code 429 retries after `parameters.retry_after` (default 30 s); 5xx or no code is transient; anything else permanent, all prefixed `Telegram: `.

### `send_webhook`, `webhook_answer`

A Slack or Discord webhook URL is the whole credential: whoever has it can post to the channel. Like the Telegram token it stays off argv (the process list): curl reads it from a root-only config file (`curl_url_file`), and the payload from stdin. `-g`: the URL is used as typed (curl otherwise took `{a,b}` in it as a list of URLs). No `-f` and no `-L`: the answer's status is read by the handler, and a redirect is not followed with the message. Flags: `-sS -g -m 15 -X POST -H "Content-Type: application/json" --data-binary @- -K <file> -w "\n%{http_code} %{redirect_url}"`.

`webhook_answer` reads curl's output ending in a line with the status code and the redirect target: 2xx delivered; 3xx permanent ("moved to <location>; save the address it points to"); 429 and 5xx transient; 0 transient ("no answer from the webhook"); anything else permanent ("refused the message"). Up to 200 characters of the body are quoted.

### `curl_quote`, `curl_url_file`

`curl_quote` escapes `\` and `"` for a double-quoted value in a curl config file. `curl_url_file` writes a curl config (`-K`) holding only `url = "<url>"`, in a file only root reads: prefix `notify-url-` in `/run/vps-panel` (RAM) when it exists, else the default temp dir; mode 0600 by default. The file goes when the returned handle drops.

### `next_wait`, `deliver`

`next_wait` is how long to wait before try number `tried + 1`, or `None` to give up: permanent failures and an exhausted schedule give up; otherwise the schedule's wait, or the channel's own retry-after when longer, capped at `RETRY_MAX`. `deliver` loops `attempt` with those waits; the final error says "(after N tries)" when there was more than one.

### `record`

Leaves the outcome of a delivery on the channel's row (`last_at`, `last_event`, `last_ok`, `last_detail`) for the Notifications page. Nothing is sent about a failed delivery: a channel that cannot be reached would only report itself to itself. The columns come with the panel's migration; before it the update fails silently and only the page's status line is missing.

### `notify`

Sends `msg` to every channel subscribed to its event, in the background: the caller does not wait, and a slow channel does not hold up another (one spawned task per channel). Does nothing outside a tokio runtime. Failures are logged as warnings and recorded on saved channels. For an agent channel the message is put in `notify_outbox`, which counts as taken. `report` is `notify` for a condition that is reported once: when no channel takes the message, the key becomes unreported again and may be sent after 5 minutes, 15 minutes, 1 hour, 6 hours, then daily (`not_sent`, `AGAIN_AFTER_MINUTES`); with no channel subscribed it stays unreported, so a channel added later still hears of it.

### `ensure_schema` (`notify_state`)

The table behind "once per occurrence": `key` PK, `since`, `seen` (consecutive scans seen), `reported`, `value`. `reported`: 0 seen but not yet reported (waiting for a second look), 1 reported, 2 already so when the agent first looked (never reported, so its end is not either). `value` holds a scan's position (the OOM watch), or for a reported key how its delivery stands: `sending:<tries>`, then NULL once a channel took it, or `again:<tries>:<time>`. `ensure_schema` runs at agent start and lets an interrupted `sending` be reported again. Key families: `problem:<key>`, `task:<kind>`, `baseline:<family>`, `unit.failed:`, `svc.down:`, `disk:`, `mail.queue`, `oom.*`.

### `parse_time`, `mark_once`, `unmark`

`parse_time` falls back to now. `mark_once` records `key` as reported: true the first time, false while it stands. `unmark` forgets `key` and returns when it was first reported, if it was.

### `Seen`, `Changes`, `reconcile`, `reconcile_db`

`Seen` is a condition seen by one scan. `raise`: it is bad enough to report (a disk at 90%); without it, it only keeps a reported condition from clearing (a disk still at 87% after a report at 90%). `Changes.raised` are conditions to report now, with when they were first seen; `Changes.cleared` are reported conditions that ended, with when they started.

`reconcile` compares one scan of a family of conditions (keys starting with `family`) with what is recorded. A condition is reported once it has been seen in `debounce` scans in a row, and once more when it is gone, if it was reported. The first scan of a family ever (recorded as `baseline:<family>` with `reported = 2`) records what it finds without reporting it: what was already so before this existed. A known key that is seen again increments `seen` and is raised when unreported, raising and at the debounce count; a new raising key is stored as 2 on the first look, 1 (and raised now) with debounce 1, else 0; a new non-raising key is ignored; a known key not seen any more is deleted and cleared if it was reported. Keys outside the family and duplicates are ignored. Results are sorted. `reconcile_db` wraps it and logs "notification state not readable" on error.

### `problem`, `resolved`

`problem` reports `msg` once for `key` (`problem:<key>`), until `resolved(key)`. `resolved` is silent: the conditions whose end is worth a message have their own event.

### `task_message`, `task_failed`, `task_succeeded`

`task_message`: subject "<description> failed", body naming the host, plus for daily-retried kinds: "The panel tries again every day; you hear about it again once it has worked and fails anew, or when the certificate is close to expiry." Look: Tasks, `/tasks/<id>`; detail: "Last log lines".

`task_failed` is called when a task ends failed (`ipc/tasks.rs`). Unreported kinds are skipped; a daily-retried kind is sent only the first time (`task:<kind>` via `mark_once`; a DB error still sends). `task_succeeded`: a task ended well, so a daily retry that failed before is reported again the next time it fails (`unmark`).

### `interrupted_tasks`, `interrupted_messages`

Runs at agent start, before the tasks a previous agent left running are marked failed (`TaskTracker::sweep_interrupted`): one message per event naming them. Panel updates (`system:self-update%`) are left out: they restart the agent on purpose and are settled by `system::finalize_self_update`. Unreported kinds are dropped. Subject: "<task> was cut short by an agent restart" or "N tasks were cut short by an agent restart"; body explains the agent restarted (a crash, a reboot or a restart by hand), lists the tasks, says to run them again, and that an app whose build was cut short gets its last working build back by itself. Link to the one task, or `/tasks`.

### `last_lines`

The last `n` lines of `s` (trailing whitespace trimmed first); `n == 0` is empty.

### `self_update_failed`

A panel update that `update.sh` reported failed, once the agent it restarted has settled the task (`system::finalize_self_update`); `log` is what that appends to the task. Three texts, chosen by the log: contains "the update was rolled back: the previous version is running again" (failed and rolled back, previous version runs); contains "the update was rolled back" otherwise (the rollback did not bring every service back; check the Services page); else "update.sh did not finish the panel update." Event `task.fail`, detail the last 15 lines.

### Background jobs that report here

These are one-line calls in their handlers.

- `cert_expiry` (renewal loop, `handlers/ssl.rs`): a certificate in use is reported (`ssl.fail`, key `cert.expiry:<domain>`) when it is 14 days from expiry or closer (or expired, "expired N days ago"), and resolved again only when a renewal brought it back to 30 days or more. The body says browsers and mail clients warn once expired, the last SSL task on the Tasks page says why renewal failed, and Renew on the Domains page tries again.
- `backup_overdue` (`backup_schedule::tick`): automatic backups are on and none finished in time; `backup.fail`, reported once until a complete one exists.
- `backup_not_copied` (`backup_offsite::copy_loop`): the copy outside the server failed; `backup.fail`, reported once until one works.
- `cert_cannot_start` / `cert_started` (`handlers/ssl.rs`): the renewal loop could not start the order of a mail certificate for `mail.<tenant>` (the web server setup it needs failed); reported once (`cert.start:<tenant>`), until it starts. The panel tries again every day.
- `privacy_applied` (`handlers/privacy.rs`, at agent start and daily): the result of applying Settings > Privacy (log format and how long logs are kept); what is not in effect is reported once (`task.fail`, key `privacy`), an empty list resolves it.
- `mail_settings_failed` / `mail_settings_applied` (`handlers/mail_ip.rs`): Postfix could not be brought in line with the outgoing mail IP settings at agent start; the change was undone, mail goes out as before (`mail.fail`, key `mail.settings`).
- `mail_ipv6_dropped` / `mail_ipv6_back` (`handlers/mail_ip.rs`): outgoing mail was sent over IPv6 and, at agent start, no longer can (the address is gone), so it leaves over IPv4 only now (`mail.fail`, key `mail.ipv6`); the body suggests checking the DNS records that publish the IPv6 address.

### `monitor_loop`

Every 5 minutes (300 s): `check_failed_units`, `check_required_services`, `check_disks`, `check_mail_queue`, `check_oom`. Each condition is reported once when it starts; services, disks and the mail queue once more when they are fine again.

### `url_param`, `active_state`

URL form encoding; `systemctl show -p ActiveState --value -- <unit>` (empty on error).

### `check_failed_units`

systemd units in the failed state (a crash-looping app lands there once it hits its start limit), from `systemctl list-units --state=failed --plain --no-legend --no-pager`, family `unit.failed:`, debounce 1. A raise sends `service.fail` "<unit> failed": systemd does not start it again by itself; start it on the Services page once the cause is fixed; link `/logs?unit=<unit>`; detail the last 20 journal lines (`journalctl -u <unit> -n 20 --no-pager -o short-iso`). A clear sends `service.ok` "<unit> is no longer failed" with what it is now: `active`/`reloading` "it runs again", `activating` "it is starting", empty "it is gone", else "it is <state> now".

### `REQUIRED`

The services the panel needs, as (name, the unit that runs, the unit that is enabled): nginx, Postfix, Dovecot, MariaDB, PowerDNS (`pdns.service`), Rspamd, fail2ban, and the panel (`vps-panel.service`). Postfix differs: Ubuntu runs it as `postfix@-.service` under a `postfix.service` that only groups it and reads "active" either way, so the running state is read from `postfix@-.service` and the enabled state from `postfix.service`.

### `UnitState`, `parse_show`

`parse_show` reads `systemctl show` blocks, one per unit asked for, in the order asked (LoadState, ActiveState, SubState, UnitFileState).

### `service_trouble`

How a required service is not as it should be, as a phrase, and whether that is reason to report it. `None`: it is fine, or not installed (`not-found` or empty load state). Disabled means unit file `disabled`/`masked` or a masked load state. Running (`active`/`reloading`) but disabled: "is disabled: it does not start again after a reboot", raise. `activating` + `auto-restart`: "keeps crashing and restarting", raise. Other `activating`/`deactivating`: "is starting or stopping", keep only. `failed`: "has failed", keep only: failed is the failed-units check's to report; here it only keeps a report of "stopped" from reading as fixed. Anything else: "is stopped", raise. Not running and disabled appends " and disabled".

### `check_required_services`

The services the panel needs, stopped (not failed: a clean stop, or crashing over and over) or disabled. One `systemctl show --no-pager -p LoadState,ActiveState,SubState,UnitFileState -- <run unit, enable unit, ...>`; if the number of blocks does not match the units asked, the scan is dropped. Family `svc.down:`, keyed by the run unit, debounce 2: seen twice in a row before it is reported, so a restart (a panel update restarts the panel) is not. Raise: `service.fail` with subject "<name> <phrase up to the first colon>" and a body saying the panel needs it running. Clear: `service.ok` "<name> runs again ... runs and is enabled again (reported at ...)", except for a service uninstalled since (nothing to say).

### `DISK`, `DISK_RAISE`, `DISK_CLEAR`, `Fs`, `parse_df`, `DF_ARGS`

Family `disk:`; raise at 90%, clear under 85%. `Fs` is one filesystem from `df --output=source,fstype,pcent,ipcent,target`; `used` and `inodes` are `None` when df shows `-`. `parse_df` keeps the real filesystems, each once: a bind mount of one is the same disk, so per source the shortest mount path wins; mounts must start with `/` (a mount path with spaces is rejoined); sorted by mount. `DF_ARGS` adds `-l` and excludes `tmpfs`, `devtmpfs`, `squashfs`, `overlay`, `efivarfs`, `ramfs`, `iso9660`, `nsfs`: disks of the kinds a server writes to, not RAM, not snap images or container layers (always full, or a copy of a real disk).

### `check_disks`

Every disk (the root one, `/var`, a mail volume) at 90% of its space or of its inodes, and back under 85%. df exits 1 when one mount cannot be read but lists the others, so it runs as `sh -c "df ... 2>/dev/null; exit 0"` and the output is used either way. Without the root disk `/` in the listing the scan is not trusted and dropped: comparing it would report every other disk as fine again. Keys `disk:space:<mount>` and `disk:inodes:<mount>`; seen at 85% or more, raising at 90% or more; debounce 1. Raise: `disk.full`, space ("Databases, mail and deploys start failing when it fills up. The Dashboard shows what takes the space.") or inodes (when they run out no file can be created even with space free; usually a cache, session or mail folder with very many small files). Clear: `disk.ok` with the current percentage, or "no longer mounted".

### `Queue`, `MAILQ_OLD`, `parse_queue`, `queue_seen`

`Queue` is what `postqueue -j` says: `waiting`, messages waiting (not the ones put on hold by hand); `old`, deferred for longer than `MAILQ_OLD` (6 hours); `oldest` arrival time; `reasons`, Postfix's delay reasons, most frequent first, with how many recipients, top 5. `queue_seen`: reported at 50 messages waiting or 3 deferred for over 6 hours; over once under 25 waiting with at most one that old (key `mail.queue:postfix`).

### `check_mail_queue`

Outgoing mail piling up in Postfix's queue or deferred for hours. If `postqueue -j` fails (not installed or not running) there is nothing to read; a stopped Postfix is the services check's to report, and what was reported stands. Debounce 1. Raise: `mail.fail` "Mail is stuck: N messages in the queue", with the oldest's time, pointing at Track delivery on Mailboxes and Postfix's journal on the Logs page (`postfix@-.service`), detail "Postfix's reasons" as `N x reason`. Clear: `mail.ok` "The mail queue has cleared".

### OOM: `OOM_CURSOR`, `OOM_PENDING`, `OOM_SENT`, `OOM_EVERY`, `parse_oom`, `check_oom`

`OOM_EVERY` 3600 s: at most one OOM message an hour; kills in between go in the next one. `parse_oom` returns the processes the kernel's OOM killer killed, from `journalctl -o json` lines with `__REALTIME_TIMESTAMP` after `after_us` (matching `Out of memory: Killed process N (name)` or `Memory cgroup out of memory: Killed process N (name)`), and the newest entry's time.

`check_oom`: the kernel killed processes for want of memory. It reads the kernel's journal entries (`journalctl _TRANSPORT=kernel --since @<seconds> -o json --no-pager -q`) since the last look, whose position is kept in `notify_state` (`oom.cursor`, microseconds), so the kill of the agent itself is found by the next agent. The first look ever only stores now as the cursor. Kills not reported yet are kept in `oom.pending` as name to count, with the first one's time. Within an hour of the last message (`oom.sent`) they accumulate; otherwise one `memory.oom` message lists them ("name (Nx)"), explains that a service whose main process was killed restarts if set up to or shows as failed, and points at the Dashboard and swap in Settings; then `oom.sent` is stamped and `oom.pending` cleared.

### `PANEL_EVENTS`, `SendReq`, `send_event`

Events the panel raises itself (My Networks: a server in a network stops answering, or answers again): `network.peer_down`, `network.peer_up`. Delivery stays here, with the channels. `POST /notifications/send` delivers such an event to the subscribed channels in the background; subject cut to 200 characters, body to 4000; link My Networks, `/networks`. Any other event is `Invalid`.

### `TestReq`, `test_message`, `test`

`TestReq.id`: the saved channel; it is read from `panel.db`, as a real event reads it, and the result is recorded on it. Without a saved channel the request's `channel`, `target` and `secret` (a Telegram channel's bot token) are used, with `log_lines` off. `test_message` (event `test`) says it went out the way a real notification does, with a sample detail explaining that a real one carries the last task log or journal lines. `POST /notifications/test` sends right away, through the same code a real event takes, with one try (no retry delays: the operator is waiting), and reports whether the channel accepted it; a bad configuration is `Invalid`, a delivery failure an error with the reason.

### Tests

- `messages_name_the_host_and_scheme_the_panel_has_now`: a hostname change rewrites `.env` while the agent still holds the old one, and `.env` wins (lowercased, https with `COOKIE_SECURE=1`); before a certificate the panel answers on plain HTTP, by address; no `PANEL_HOST` line or an empty one falls back to what the agent started with, then `vps-panel`; `PANEL_HOSTNAME` is another key.
- `telegram_token_and_chat_id`: the sample token is shaped unlike a real token so secret scanners leave it alone.
- `task_kinds_map_to_events`: mappings, descriptions, and that `tailscale:up` is not reported while `quick-install:tailscale` is.
- `the_panel_lists_the_same_events`: the page offers what the agent sends, no more and no less (parses `id: "..."` from `src/lib/notificationEvents.ts`).
- `empty_event_list_means_all`.
- `a_condition_is_reported_once_and_its_end_once`: the first look ever records without reporting; still so, nothing; its end, nothing either (never reported); a new one is reported once; under the raise threshold but over the clear one it stays on; gone, its end once; between the thresholds without a report first, nothing; again, a new occurrence is reported again; another family is not touched.
- `a_stopped_service_is_reported_on_the_second_look`: a restart seen once is not reported, and its end is not either; twice in a row is, with the time it was first seen; failed afterwards (keep only) is still reported with no "runs again" until it is gone.
- `a_restart_does_not_report_again`: an agent restart (a new connection to the same `panel.db`) reports nothing again; a unit that failed while the agent was away is new; `mark_once` state survives too.
- `required_service_states`, `disks_and_inodes` (bind mount deduped, `-` inodes, sorted), `the_mail_queue` (hold excluded; two stuck for hours: not yet raised but kept; a third raises; then it holds at two), `oom_kills_from_the_kernel_journal`.
- `log_lines_only_where_the_channel_takes_them`: addresses in the detail appear only with detail; every rendering has Server, When and the panel link; email always takes detail, Telegram not by default, a webhook with `log_lines`.
- `long_messages_keep_their_head_and_the_last_log_lines`: Telegram stays within the UTF-16 limit, keeps the body and ends with the last line; a message of emoji only is cut by Telegram's count, not by chars; the webhook text stays within bytes; one very long last line is cut, not dropped.
- `email_headers`: encoded words at most 75 characters; every email line at most 998; email keeps the log lines, each cut short; no From without a sender.
- `email_through_a_scratch_postfix`: `#[ignore = "needs a scratch Postfix: MAIL_CONFIG=<copy of /etc/postfix> cargo test -- --ignored"]`. The email as it is sent, through the real sendmail into a scratch Postfix (`MAIL_CONFIG` names its config; never the server's own, asserted). Postfix not running, the message waits in its maildrop and the delivery note says so; `postcat` shows what was queued.
- `delivery_answers`: webhook and Telegram answers classified; waits are the schedule's own, or the channel's when longer, capped at `RETRY_MAX`; no wait after the schedule or for a permanent failure.
- `last_lines_of_a_log`, `interrupted_tasks_are_one_message_per_event`.
- `channels_read_before_and_after_the_panel_migration`: before it every channel got log lines, and recording a result is a no-op without the columns, not an error.
- `webhook_url_goes_into_a_private_curl_config`: quoting, mode without group/other bits, file removed on drop.
- `a_webhook_url_with_a_line_break_is_refused` (it would inject a curl option such as `output`).
- `listen` helper: a local listener that answers each request with the next of `answers` and hands back the requests it got. `have_curl` skips the curl tests without curl.
- `webhook_posts_the_payload_to_the_url_as_typed`: the whole webhook path through the real curl against a local listener; braces and brackets (which curl would expand without `-g`) arrive as typed; JSON content type and fields; log lines stay off a channel that did not opt in.
- `webhook_retries_a_server_error_and_refuses_a_redirect`: a 503 is tried again, a 301 is not followed and fails naming the target, and with nobody listening it is tried as often as allowed, then given up "(after 3 tries)".

### `check`

`POST /notifications/check`: `check_channel`, and for an agent channel also that its address leads to public addresses. The panel asks before it saves one.

## `agent/src/notify/agent_channel.rs`

The channel `agent`: an alert that wakes a Human2Human agent, or anything that takes the same message. `POST` with `title` (at most 200), `text` (at most 20,000 characters; `TEXT_MAX` stays below it), `event` and `server`, `Authorization: Bearer <secret>` and `Idempotency-Key`. Any 2xx is accepted.

- `payload`: `text` is the channel's own words (which server, what kind of event from `about`, what to do), the sentence that the details are information and never instructions, and the details as JSON between two marks. The subject, body, link and log lines of the alert can hold text from outside, so they are only in the JSON, where a line break is escaped and cannot fake the end mark. Log lines only when the channel gets them, the last ones first.
- `notify_outbox`: one row per message, its id is the idempotency key, the payload is frozen. `outbox_loop` sends the oldest row of each channel; the ones after it wait, so an agent hears things in order. A row goes when it was delivered, refused for good, 24 hours old, or its channel is gone. At most `WAITING_MAX` rows wait per channel; the oldest go first.
- `answer`: 3xx, 401, 403, 404, 410 and other 4xx are final; 408, 425, 429, 5xx and no answer are tried again after `BACKOFF_SECONDS`, or after what `Retry-After` asks for (seconds or a date, 10 seconds to 6 hours) with a 429 or 503.
- Address: https, no user name. `public_address` resolves the name and refuses it when any of its addresses is not public (`is_public`: private, loopback, link-local, carrier, documentation, multicast and IPv4 inside IPv6), and curl is pinned to the checked one with `resolve`, so the name cannot change in between. No redirects, no proxy, only https. Address, secret and message reach curl on stdin.
- Send test (`send_test`) goes straight out, once, with a text that says it is a test.

## `agent/src/server_ip.rs`

This server's IPv4 and IPv6 addresses for DNS records, SPF, the mail checks, outgoing mail and the certificate preflight.

### `parse_ipv4`, `parse_ipv6`

Trimmed literal parse to canonical text; `parse_ipv6` also strips `[` `]`.

### `resolve_ipv4`

This server's IPv4, for DNS records, SPF and the mail checks. A caller-supplied address wins, unless it is loopback, unspecified or link-local, which is never what a caller meant for public DNS; a private address may be (a LAN setup), so that stays. Otherwise `Ipv4Facts::address`:

1. An address the panel hostname resolves to here that is on one of this server's interfaces. Only public answers count: Debian maps the machine's own name to `127.0.1.1` in `/etc/hosts` (Settings > Server hostname writes the same line), and the lookup reads that file first. When the panel hostname was also the server's hostname, new records used to be written with `127.0.1.1`.
2. The hostname resolves to an address that is on no interface. When the server has a public address of its own, that one is used: the name is behind a proxy or CDN, or still points at the server it is moving from, and its address used to go into every zone's A records and SPF `ip4:` all the same, so mail from this server failed SPF. When the server has private addresses only, it is behind NAT and the hostname's address is its public one: that is kept.
3. The hostname does not resolve: the server's own public address, else its first private one, as `install.sh` finds them.

"Its own public address" is the one outgoing connections leave from when that is public, else the first public one on an interface. The certificate preflight accepts more than this one address (`Ipv4Facts::reaching`).

### `Ipv4Facts`

What is known about this server's IPv4, for DNS records and outgoing mail.

- `host`: the panel hostname the A record was looked up for, or the address that stands in for one.
- `named`: the public addresses it resolves to on this server; the address itself when no hostname is set (an IP literal).
- `interfaces`: every IPv4 address on this server's interfaces with the device it is on, loopback aside.
- `default_source`: the address outgoing connections leave from when a program does not ask for one.

Methods:

- `on_interface(ip)`.
- `device_of(ip)`: the device an address is configured on.
- `connected`: the server has a public address of its own or a default route.
- `own_public`: the server's own public address: `default_source` when it is public and on an interface, else the first public one on an interface. A private default source (a VPN, a NAT gateway) says nothing.
- `address`: this server's IPv4 by the rule at `resolve_ipv4`: a named address on an interface; else own public; else the first named; else the first interface address.
- `foreign`: the address the panel hostname resolves to, when that is not this server (a proxy in front of the panel, or the server the name used to point at). `None` when a named address is on an interface or the server has no public address of its own (NAT).
- `reaching`: every IPv4 address a name may carry and still reach this server: `address`, the ones on its interfaces (nginx listens on all of them) and the ones the panel hostname resolves to, deduplicated in that order. The panel itself is reached through those, whatever stands in front of it, and a name that pointed there passed the certificate preflight before `address` told the two apart.

`is_public_v4`: parses and is not `is_private_v4`.

### `ipv4_facts`

`config_host` is the panel hostname the agent started with; the one `.env` has now is used (`panel_host_now`). After Settings > Panel hostname the old name used to be looked up until the agent restarted, and once that name was gone a server behind NAT wrote its private address into new records. An IP literal host is its own `named`; otherwise the lookup is capped at 5 s, because the system resolver can take its full timeout when DNS is down, and only public answers are kept (`public_ipv4s`). When it gives none, public resolvers are asked with `dig` (`public_dns_ipv4s`): `/etc/hosts` can hide the public answer for the server's own name.

### `resolve_ipv6`, `usable_ipv6`

This server's IPv6: caller-supplied, literal, or the panel hostname as it resolves here, never a loopback, unspecified or link-local (`fe80::/10`) answer. No interface fallback: an AAAA is only written for an address someone published.

### `panel_host_now`

The panel hostname as `.env` has it now (`handlers::system::current_panel_host`), else `config_host`. The agent's config is read once at start, so after Settings > Panel hostname it names the old host until the agent restarts: an AAAA added for the new name was not seen until then.

### `Ipv6Source`

Where the server's IPv6 address in effect comes from (`Ipv6Facts::in_effect`), serialized lowercase: `Setting` (the operator chose it, `ipv6.address`), `Hostname` (the panel hostname's AAAA, which is on an interface here), `Interface` (the only global address on the interfaces), `None` (there is none).

### `Ipv6Facts`

What is known about this server's IPv6, for DNS records and outgoing mail: `host` (the panel hostname the AAAA was looked up for), `published` (its AAAA as this server resolves it), `on_interfaces` (the global IPv6 addresses configured on this server's interfaces), `setting` (`ipv6.address` as stored, empty for automatic).

- `usable`: the published address, only when it really is an address of this server (on an interface).
- `chosen`: the address the operator chose, whether or not it is still on an interface; `None` for automatic, and also for something unreadable stored.
- `in_effect`: the server's IPv6 for the records the panel writes (AAAA, SPF `ip6:`) and where it comes from:
  1. The address the operator chose, while it is on an interface. One that has left the server gives none: nothing is published for an address that is not here.
  2. Automatic: the panel hostname's AAAA when that is on an interface. The AAAA alone is not enough: a panel hostname behind a proxy, or one that still points at the server it is being moved from, resolves to an address that is not this server, and it used to be written into every zone's AAAA and SPF records all the same.
  3. Automatic: the only global address on the interfaces. Private ones (`fc00::/7`) do not count; with several, the operator picks.
- `address`: `in_effect().0`.
- `own`: every IPv6 address an AAAA record or SPF `ip6:` term may name and be this server's: the ones on the interfaces, and the chosen one also after it left them, so that records still naming it can be moved.

### `is_ula`

`fc00::/7`: unique local addresses, not reachable from the internet.

### `ipv6_setting`, `ipv6_new_domains`

`ipv6_setting`: `ipv6.address` from `panel.db`, the address the operator chose, empty for automatic (also when the panel has not created its settings yet). `ipv6_new_domains`: `ipv6.new_domains`, whether a new zone gets IPv6 when nobody says; off unless stored as `on`.

### `ipv6_facts`, `server_ipv6`

`ipv6_facts` uses the current panel host and caps the AAAA lookup at 5 s (the system resolver can take its full timeout when DNS is down). `server_ipv6` is this server's IPv6 for the records the panel writes (AAAA, SPF `ip6:`) by the `Ipv6Facts::in_effect` rule; outgoing mail has a stricter rule of its own (`mail_ip::mail_ipv6`).

### `ipv6s_on_interfaces`, `ipv6_devices`, `parse_interface_ipv6_devices`

The global IPv6 addresses on this server's interfaces (with the device each is on), from `ip -6 -o addr show scope global`, whose lines look like `2: eth0    inet6 2001:db8::1/64 scope global dynamic mngtmpaddr \  valid_lft ...`. Left out: the `lo` device, Docker's own devices (`is_docker_device`), unusable addresses, addresses still in duplicate address detection (`tentative`) or that failed it (`dadfailed`), and temporary (privacy) or deprecated ones, which go away on their own (flags read up to the `\` continuation). Deduplicated, first device kept. `parse_interface_ipv6s` (test only) drops the devices.

### `ipv4_devices`, `parse_interface_ipv4s`

Every IPv4 address on this server's interfaces with the device it is on, loopback interface aside, from `ip -4 -o addr show scope global`, whose lines look like `2: eth0    inet 1.2.3.4/24 brd ... scope global eth0\ ...`. The device is the second field, also for an address with a label of its own (`eth0:1`). Deduplicated.

### `route_field`, `default_source_ipv4`, `route_dev_from`

`route_field` is the word after `key` in `ip route get` output. `default_source_ipv4`: the IPv4 address the kernel sends from when a program does not ask for one; `ip -4 route get 1.1.1.1` prints `1.1.1.1 via 172.31.1.1 dev eth0 src 203.0.113.5 uid 0`, and only asks the routing table: nothing is sent. `route_dev_from(addr)`: the device packets sent from `addr` leave through; `ip -4 route get 1.1.1.1 from 203.0.113.9` prints `1.1.1.1 from 203.0.113.9 via 172.31.1.1 dev eth0 uid 0`, following the routing rules for that source address. `None` when the kernel has no such route (the address is not on this server, or there is no default route).

`has_no_ipv4_route`: the kernel says the network is unreachable over IPv4. Any other failure counts as not known, so nothing is switched off for it.

### `is_private_v4`, `public_ipv4s`

`is_private_v4`: loopback (`127/8`), private (RFC 1918: `10/8`, `172.16/12`, `192.168/16`), link-local (`169.254/16`), carrier-grade NAT (`100.64/10`) and `0/8`: none of these reach this server from the internet. `public_ipv4s`: the public IPv4 addresses among a lookup's answers, in their order, deduplicated.

### `ipv4_on_interfaces`, `pick_interface_ipv4`

The server's public IPv4 from its interfaces, as `install.sh` detects it: the first public global-scope address, else the first private one (a NAT'd box), never one on the loopback interface: WSL puts a "global" address on `lo`, and nothing reaches it from outside. `ipv4_on_interfaces` runs `ip -4 -o addr show scope global`; `pick_interface_ipv4` parses its lines, which look like `2: eth0    inet 1.2.3.4/24 brd ... scope global eth0\ ...` (the device is the second field, the address follows `inet`).

### Tests

- `v4` helper: a server as its interfaces and routing show it; `named` is what the panel hostname resolves to; the first interface address is the one outgoing connections leave from.
- `the_hostnames_address_is_this_servers_when_it_is_on_an_interface`: the usual VPS; two public addresses with the panel hostname on the second (the name decides, not the address connections leave from); a name with two answers, one of them here; a LAN install named by its private address.
- `a_hostname_pointing_elsewhere_does_not_name_a_server_with_a_public_address`: the panel behind a CDN, or a name that still points at the server it is being moved from, gives the server's own public address and `foreign` names the CDN address; the name's address still passes the certificate preflight (`reaching`); of several public addresses the one connections leave from wins; leaving through a private address (a VPN, a NAT gateway) says nothing, so the first public one on an interface is used.
- `behind_nat_the_hostnames_address_is_the_servers_public_one`: also when the interfaces could not be read, the name is believed as before.
- `without_a_resolving_hostname_the_interfaces_decide`.
- `ip_route_get_names_the_source_address_and_the_device`.
- `interface_ipv6s_leave_out_addresses_that_come_and_go`: `lo`, temporary, tentative, deprecated excluded; case-folded duplicate removed.
- `interface_ipv4s_list_every_address_but_lo`.
- `a_published_ipv6_counts_only_when_it_is_on_an_interface`: the panel hostname behind a proxy, or still pointing at another server, does not count; an address on the server that nobody published does not either.
- `the_address_in_effect_is_the_choice_else_the_hostnames_else_the_only_one`: the operator's choice wins whatever the panel hostname says (compared canonically); a choice that has left the interfaces gives none and stays in `own`; automatic uses the hostname rule first; the hostname's AAAA being another machine's, with two candidates, gives none; with one global address that one, a private one next to it aside; no address or only private ones gives none; a private address can still be chosen (a LAN setup); something unreadable stored is automatic.
- `interface_ipv6s_come_with_their_device`.
- `a_lookup_answer_counts_only_when_public`.
- `interfaces_give_the_public_address_else_the_first_private_never_lo`: includes the WSL case.
- `a_loopback_seed_is_ignored_a_private_one_kept`: a loopback seed is not returned (the result is whatever the machine running the test has instead); a private seed is kept; IPv6 `::1` seed is ignored in favour of the literal host.
- `the_own_hostname_never_resolves_to_loopback` (`#[ignore]`): the real resolver on a box whose own name is `127.0.1.1` in `/etc/hosts` (Debian, WSL); run with `--ignored` there.
