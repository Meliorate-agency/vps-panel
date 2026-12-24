# Agent core and apps

This is the per-file reference for the agent's core modules (`auth.rs`, `config.rs`, `error.rs`, `exec.rs`, `fs_atomic.rs`) and its app handlers (`handlers/agent_env.rs`, `handlers/app_git.rs`, `handlers/app_update_queue.rs`, `handlers/apps.rs`). It holds what the source comments of these files used to say, anchored to the symbol each fact belongs to. `docs/INTERNALS.md` is the overview; read it first for how the panel, the agent and the host fit together.

## `agent/src/auth.rs`

The agent's HTTP-over-unix-socket authentication: who may connect, and the bearer token check.

### `PeerCred`

Who is on the other end of the unix socket, read with `SO_PEERCRED`. `uid` is `None` when the kernel does not say. The `Connected` impl for `IncomingStream<UnixListener>` fills it from `stream.io().peer_cred()` for every accepted connection (unix only).

### `bearer_auth`

Middleware run before every agent route, in this order:

1. Peer check. Only root (uid 0) and the panel's own user (`config.vps_panel_uid`) may talk to the agent, whatever else can open the socket or has read the token. History: `www-data` used to be in the socket's group and could read the token, so the socket's group and the token alone were not a sufficient boundary. Any other peer (or a peer whose uid is unknown) is refused with `AgentError::Forbidden` (403) and a `refused an agent connection from another user` warning. The check only runs when `vps_panel_uid` is `Some` (the `vps-panel` user exists); see `Config::vps_panel_uid`.
2. Token check. `Authorization: Bearer <token>` must be present (else 401 `Unauthorized`), and the token is compared with `config.agent_token` in constant time (`subtle::ConstantTimeEq`) after a length check; a mismatch is 401.

## `agent/src/config.rs`

`Config` is the agent's runtime configuration, read once from the environment (`/etc/vps-panel/.env` via systemd) by `Config::from_env`.

### `Config` fields and `Config::from_env`

- `agent_token`: `AGENT_TOKEN`, required, at least 32 characters (`AGENT_TOKEN too short (need >= 32 chars)` otherwise).
- `socket_path`: `AGENT_SOCKET`, default `/run/vps-panel/agent.sock`.
- `panel_db_path`: `PANEL_DB_PATH`, default `/var/lib/vps-panel/panel.db`.
- `mariadb_url`: `MARIADB_URL`, default `mysql://root@localhost:3306/mysql?socket=/var/run/mysqld/mysqld.sock`.
- `restic_password`: `RESTIC_PASSWORD`, required. `restic_repository`: `RESTIC_REPOSITORY`, default `/var/backups/vps-panel`.
- `panel_host`: `PANEL_HOST`, required. `acme_email`: `ACME_EMAIL`, default `admin@<panel_host>`. `acme_directory`: `ACME_DIRECTORY`, default `https://acme-v02.api.letsencrypt.org/directory`.
- `vps_panel_gid`: gid of group `vps-panel`, `0` when it does not exist.
- `vps_panel_uid`: the panel's uid (user `vps-panel`). Together with root, the only peer the agent socket serves (`auth::bearer_auth`). `None` when the user does not exist, which switches the peer check off.
- `apps_uid` / `apps_gid`: uid and gid of user/group `apps`, `0` when missing.

`lookup_uid` / `lookup_gid` resolve names with `nix::unistd::User::from_name` / `Group::from_name`; on non-unix builds they return `None`.

## `agent/src/error.rs`

`AgentError` is the one error type of every handler (`AgentResult<T>`), and its `IntoResponse` maps each variant to an HTTP status and a stable `code` string in the JSON body `{ error, code }`:

| Variant | Status | `code` |
| --- | --- | --- |
| `Unauthorized` | 401 | `unauthorized` |
| `Forbidden` | 403 | `forbidden` |
| `NotFound` | 404 | `not_found` |
| `Conflict(String)` | 409 | `conflict` |
| `Invalid(String)` | 400 | `invalid` |
| `Subprocess { cmd, code, stderr }` | 500 | `subprocess` |
| `Io` | 500 | `io` |
| `Sqlite` | 500 | `sqlite` |
| `MariaDb` | 500 | `mariadb` |
| `Other(anyhow)` | 500 | `internal` |

Every 5xx is also logged with `tracing::error!`. `Subprocess` displays as ``subprocess `<cmd>` failed (exit <code>): <stderr>``.

`Forbidden` carries `#[allow(dead_code)]` with the note "kept available for future 403-class handlers": it was added before it had a user. It is now returned by `auth::bearer_auth` for a peer that is neither root nor the panel user, so the allow is a leftover.

## `agent/src/exec.rs`

Every subprocess the agent runs goes through this module. It strips the agent's secrets from the child environment, configures git, kills children whose caller gave up, and never lets a background process that inherited the output pipes hang the agent.

### `DRAIN_AFTER_EXIT`

`2` seconds: how long output is still read after the command itself exits. A background process the command started (a daemon, `nohup x &`) inherits the pipes and can hold them open forever; waiting for their EOF hung the agent. Used by `collect` and `stream_child`.

### `GIT_ENV`

Set on every `git` the agent runs (applied in `command` when `cmd == "git"`): never prompt, and give up on a stalled network instead of hanging the deploy or update forever.

- `GIT_TERMINAL_PROMPT=0`
- `GIT_HTTP_LOW_SPEED_LIMIT=1000` with `GIT_HTTP_LOW_SPEED_TIME=60` (below 1000 bytes/s for 60 s aborts an http transfer)
- `GIT_SSH_COMMAND=ssh -o BatchMode=yes -o ConnectTimeout=20 -o ServerAliveInterval=15 -o ServerAliveCountMax=4`

Note this only applies when the program is literally `git`; a git run through `runuser` (see `app_git::owner_git_argv`) gets its environment from that argv instead.

### `AGENT_SECRET_ENV`

The agent's own secrets, which `/etc/vps-panel/.env` puts in its environment: `AGENT_TOKEN`, `JWT_SECRET`, `ADMIN_INITIAL_PASSWORD`, `RESTIC_PASSWORD`. `command` removes all four from every child; a child only gets one its caller passes explicitly (restic gets `RESTIC_PASSWORD` that way through `run_envs`). History: every child used to inherit them, including the ones that run as another user: git as `apps` runs the hooks of a checkout the app can write, and the terminal's "run as" commands are an app's own build scripts. `pub` so other modules can reuse the list.

### `command`

Builds every `tokio::process::Command`: removes `AGENT_SECRET_ENV`, adds `GIT_ENV` for `git`, and sets `kill_on_drop(true)`: a caller that times out drops the future, and the child dies with it instead of running on unobserved.

### `run`, `run_envs`

Run with stdin `/dev/null`, collect stdout, fail with `AgentError::Subprocess` (carrying stderr) on a non-zero exit. `run_envs` adds explicit environment variables (these do reach the child even when named in `AGENT_SECRET_ENV`).

### `run_with_input`

Runs a command with `stdin_data` on its stdin. The input is written while the output is read (a `tokio::select!` over the writer future and `collect`). Writing all of it first deadlocked with a child that fills its stdout pipe before it has read everything: each side waited for the other to empty a full pipe.

- The select is `biased` with the writer first, so `written` is only `None` after the loop when the write was really still blocked.
- The command's own result is checked first (`out?`): a command that failed says why on stderr, which is worth more than the broken pipe its early exit gave the writer.
- Then the write result: `Some(Err(e))` is an `Io` error; `None` (still writing when the command exited) is reported as `BrokenPipe` with `<cmd> exited before it had read all of its input`, which is what the old `write_all` would have failed with (EPIPE). So a command that exits 0 without reading its whole (large) input is still an error, while a small input it never reads fits in the pipe and is fine.

### `collect`

Reads stdout and stderr to the end, or until `DRAIN_AFTER_EXIT` after the command exits (whichever comes first), then fails on a non-zero exit (`code` is `-1` when a signal ended it). Output is decoded lossily.

### `read_all`

Reads a stream to EOF in 8192-byte chunks.

### `run_streaming`, `run_streaming_envs`

Hand each output line to `on_line` and return the exit code (`-1` for a signal). A non-zero exit is not an error here; callers decide.

### `stream_child`

Hands the child's stdout and stderr to `on_line` a line at a time, until both end or `DRAIN_AFTER_EXIT` after the child exits.

- Lines are split on bytes (`read_until(b'\n')`) and decoded lossily. `lines()` fails on the first byte that is not UTF-8, which ended the run (and killed the child) of any build that printed one.
- Each stream is read until its own EOF (`out_done` / `err_done`). The old loop kept polling a finished stderr (busy-spinning a core) and waited for stdout EOF even after the command had exited.
- `read_until` keeps what it has read in the buffer when another select branch wins, so nothing is lost between iterations.
- When the child exits, a drain deadline of `DRAIN_AFTER_EXIT` starts; reaching it breaks the loop.
- After the loop, a last line with no newline (ended by EOF or by the drain deadline) is still emitted for each stream.
- Returns the exit status, waiting for it if the loop ended on EOF before the exit was seen.

### `Ended`

How a `run_streaming_limited` command ended: `Exited(i32)` on its own, with this exit code (`-1`: a signal ended it); `TimedOut`: it was still running at the limit and was stopped.

### `GROUP_KILL_GRACE`

`5` seconds between SIGTERM and SIGKILL for a process group.

### `ProcessGroup`

The process group of a command started by `run_streaming_limited`. Dropped while the command may still be running (its caller gave up, or reading its output failed), the whole group gets SIGTERM, and SIGKILL after `grace`.

Why: `kill_on_drop` reaches only the one process the agent started. For a build that is `sudo`, and SIGKILL is the one signal sudo cannot pass on: npm and everything it had started ran on with nobody watching. The terminal's `ProcessGroup` (`terminal.rs`) is the same idea; this one sends SIGTERM first so npm can stop its own children.

- `signal(kill)`: SIGTERM (`false`) or SIGKILL (`true`) to the group, if still armed.
- `disarm`: the command was reaped, there is nothing left to stop (clears `pgid`, so the drop does nothing).
- `Drop`: SIGTERM now, then SIGKILL after `grace` from a plain `std::thread`, not a tokio task, because the drop also runs while the runtime is shutting down. If the thread cannot be spawned, SIGKILL is sent at once.

### `signal_group`

`killpg` with SIGTERM or SIGKILL; the error is ignored, since ESRCH just means every process of the group has already exited. No-op on non-unix.

### `run_streaming_limited` and `run_streaming_group`

`run_streaming_envs` for a command that must not run forever and whose children must not outlive it. It runs in a process group of its own; one still running after `limit` is stopped, the whole group, with SIGTERM and then SIGKILL, and so is one whose returned future is dropped. A command that ends on its own is left as `run_streaming_envs` leaves it. `run_streaming_limited` uses `GROUP_KILL_GRACE`; `run_streaming_group` takes the grace as a parameter (tests use short ones).

`run_streaming_as_user` runs an argv in a folder as another user (`setuid`/`setgid` before exec, supplementary groups dropped, umask 022) with exactly the environment given, none of the agent's. The values are never on a command line, where `ps` would show them. It shares `stream_group` with `run_streaming_group`.

Steps in `run_streaming_group` (through `stream_group`):

- `process_group(0)`: the group id is the child's pid, so one signal reaches everything it starts.
- If the stream finishes within `limit`: an error from it is returned with `group` still armed, and its drop stops the command; success disarms and returns `Exited(code)`.
- At the limit: SIGTERM to the group, then keep streaming for up to `grace` so what it prints while it shuts down still reaches the log.
- Then SIGKILL to the group for whatever ignored SIGTERM. This is safe against pid reuse: the child is not reaped before this point, or was reaped just now, so its pid (the group id) has not been handed out again.
- Then `child.kill()` by pid as well, should it have left the group. Disarm, return `TimedOut`.

### `take_line`

The line in `buf` without its `\n` or `\r\n`, with bytes that are not UTF-8 replaced (U+FFFD); leaves `buf` empty.

### Tests (`#[cfg(all(test, unix))]`)

- `run_returns_when_a_background_child_keeps_the_pipes` / `streaming_returns_when_a_background_child_keeps_the_pipes`: `sleep 30 &` holding the pipes does not stop `run` / `run_streaming` from returning (under 10 s).
- `streaming_survives_output_that_is_not_utf8`: a `\351` byte becomes U+FFFD, `\r\n` is stripped, and an unterminated stderr `tail` still arrives.
- `children_do_not_inherit_the_agent_secrets`: `JWT_SECRET` / `RESTIC_PASSWORD` set in the agent are not seen by a child; one the caller passes explicitly (`run_envs`) still arrives.
- `running(pid)`: whether a pid is still running, a zombie nobody reaped counting as not running. It reads `/proc/<pid>/stat`, whose format is `<pid> (<comm>) <state> ...`: the state follows the last `)`. `gone(pid)` polls it 50 times at 100 ms.
- `a_command_past_its_limit_is_stopped_with_its_children`: `sh` starts a child and waits for it, as sudo does with npm, and npm with a build that watches for changes; after the 400 ms limit the child is gone too.
- `children_that_ignore_sigterm_are_killed`: a `trap '' TERM` script is still killed after the grace.
- `dropping_a_limited_command_stops_its_children`: aborting the task that awaits `run_streaming_limited` kills the child.
- `a_limited_command_that_ends_in_time_reports_its_exit_code`: `Exited(7)`, with an explicit env var and stderr lines delivered.
- `input_larger_than_a_pipe_does_not_deadlock_with_the_output`: `cat` fills its stdout pipe (64 KiB) long before it has read 1 MiB; `run_with_input` must finish within 20 s and return the whole input.
- `a_failed_command_with_unread_input_reports_its_own_error`: the child's stderr (`refused`) wins over the broken pipe; one that succeeds without reading it all (`true` with 1 MiB) is still an error, as before; a small input it never reads is fine, as before.
- `run_reports_failure_with_stderr`: the error text carries stderr or the exit code.

## `agent/src/fs_atomic.rs`

File writes and permission changes the agent (running as root) makes in places other users may control, without following symlinks those users planted.

### `write`

Writes `content` to `path` atomically: a fresh temp file next to it, fsync, set `mode` (octal, e.g. `0o640`), rename over `path`.

- The temp name is `.vps-panel.<file name>.<pid>.<12 hex of a uuid>.tmp`, unique per call and created with `O_EXCL` (`create_new`). With a name that was only unique per process, two concurrent writes of the same file (two cert tasks for one domain) shared one temp file and could rename each other's half-written content into place, and a symlink planted at the predictable name would have been followed.
- The temp file is removed when any step fails.
- Everything happens inside the opened parent folder (`Dir::walk`), so a parent path that runs through a symlink a non-root user owns is refused, and swapping the path meanwhile changes nothing.
- The target itself may be a symlink: the rename replaces the link, it never writes through it.

### `Dir`, `read_user_file`

An opened folder (an `O_PATH` descriptor). Everything inside it is reached through `/proc/self/fd/<n>/<name>` or an `*at` call, so nobody can swap the folder between the check and the use. The agent runs as root and works in folders other users control (their home for SSH keys, an app's folder, Drive).

- `open` walks the path from the root down. A symlink is followed only when root owns it (`/var/run -> /run`); one a user owns is refused with `refusing to follow <path>: it is a symlink owned by uid <uid>` (`Invalid`). `walk` also creates what is missing (`Create::Folders(mode)`).
- `stat`, `has`, `read_file` (regular files only), `create_file` (`O_EXCL`), `make_dir`, `chmod`, `chown`, `rename`, `remove_file` never follow a link at the last name.
- `read_user_file(path)`: the content of a file in a user's folder, `None` when it is not there, an error for a user's link.

### `chmod`

chmod that never follows a symlink (it fails on one instead), so a link a user swapped in cannot point the new mode at another file. It opens the path with `O_NOFOLLOW | O_NONBLOCK` (`O_NONBLOCK` so opening a FIFO cannot hang) and sets the mode on the open file, in `spawn_blocking`. `ELOOP` is reported as `refusing to chmod <path>: it is a symlink` (`Invalid`).

### `chown_blocking`

Changes the owner of the file at that name and never follows a symlink, in the folder opened by `Dir`.

### `ensure_dir`

Creates a directory and applies `mode` to every directory it actually creates, not just the leaf. The agent service runs with `UMask=0007` (so `panel.db` sidecars are group-writable), which means `create_dir_all` builds intermediate directories with mode `0o770`. For paths like `/var/www/vps-panel-acme/.well-known/acme-challenge/` that broke HTTP-01 validation: nginx (`www-data`, not in the root group) could not traverse the umask-default `.well-known/` even though the leaf was chmod'd `0o755`.

Strategy: `Dir::walk` opens one component after the other from the root down and creates and chmods each missing one inside the folder it just opened (an `AlreadyExists` race is tolerated). Pre-existing directories are left untouched: it never broadens permissions on a path the operator may have deliberately locked down.

### `remove_if_exists`

`remove_file` that treats `NotFound` as success.

### Tests (`#[cfg(all(test, unix))]`)

- `as_root()`: the checks key on the symlink's owner, so they only mean something when the tests run as a normal user (a root-owned link is trusted); `refuses_a_user_owned_symlink_in_the_parent_chain` returns early as root.
- `refuses_a_user_owned_symlink_in_the_parent_chain`: opening and writing through `link/` is refused and creates nothing under the real directory; the real path works.
- `write_replaces_a_symlink_target_instead_of_following_it`: the victim the link pointed to keeps its content, and the target becomes a regular file.
- `chmod_refuses_symlinks_and_sets_modes`.

## `agent/src/handlers/agent_env.rs`

Write-only env variables for AI agents: the backend of the MCP tools `apps.add_env` (route `POST /apps/{name}/env/append`) and `apps.replace_env` (route `POST /apps/{name}/env/replace`), both with `{ key, value }`, plus `apps.list_env_names` (route `GET /apps/{name}/env/names`).

### Rules (`validate_agent_key`, `validate_agent_value`)

- Name: `BY_AGENT_` (`AGENT_ENV_PREFIX`) then at least one of `A-Z`, `0-9`, `_`, at most `MAX_KEY_LEN` (128) characters. The prefix keeps an agent away from names that change how a program starts (`NODE_OPTIONS`, `LD_PRELOAD`, `PATH`, `BASH_ENV`, ...) and from every name the app already uses.
- Value: at most `MAX_VALUE_LEN` (8192) bytes, no `\n`, `\r` or `\0`: a line break would let one value add a second variable.
- Error messages never contain the value.

### `validate_replace_key`

For `replace_at`: any valid env name (an existing variable may be lower-case) up to 128 characters, except `PROTECTED_NAMES` and names starting `LD_` or `DYLD_`, compared upper-cased: variables that change how a program starts (`NODE_OPTIONS`, `PATH`, `BASH_ENV`, `PYTHONPATH`, ...) or `PORT`, which the panel owns (`rewrite_env_file_port`).

### `append_at`

The whole operation, with the env directory as a parameter so tests run in a temp dir; `append_env` (the handler) calls it with `/etc/vps-panel/apps`, the app's Docker-ness and `apps_gid`. Under a process-wide lock (`APPEND_LOCK`, so two appends cannot both pass the exists check):

1. The app must already have `<name>.env` (any deployed app has one, `write_deploy_env`); otherwise refused and nothing is created.
2. `key_exists`: refused with `Conflict` when the parsed file has the name, or when any raw line starts with it followed by `=` (after spaces), so a line the parser skips still counts. Existing variables are never changed.
3. A copy of the file goes to `env-backups/<name>.env.<UTC stamp>` (dir `0700`, file `0600`), and `prune_backups` keeps the newest `KEEP_BACKUPS` (20) per app.
4. One line is appended to the raw text (a missing final newline is added first), so comments and the other lines stay byte for byte. systemd apps get `systemd_env_quote`d values (from `apps.rs`), Docker apps the plain `KEY=value` docker reads. Written atomically `0640`, chowned `root:apps`.

Nothing is restarted (`restarted: false`): the value takes effect at the next restart, or after an Update for build-time variables. The handler logs `agent env variable appended` with app and key only.

### `names_at`

The names in `<name>.env` as `parse_app_env` reads them (so commented lines are not names), sorted and de-duplicated, with nothing about values. An app without an env file is refused like the other two. Handler: `env_names`.

### `replace_at`

Same lock, env-file and backup steps (`read_env`, `backup_then_write`). The name must already be in the parsed file (`parse_app_env`), else refused with nothing written and no backup; every entry with that name gets the new value and the file is rendered again with `render_app_env`, the way `patch_env` does, so comments and quoting style of other lines are normalised. Logs `agent env variable replaced`.

## `agent/src/handlers/app_command.rs`

`POST /apps/{name}/command` `{ command, shell }`: runs one command in a Node app's source folder for the MCP tool `apps.run_command`. Whether a command is approved is decided by the panel (`src/lib/mcpCommands.ts`); this handler makes sure that a listed command is a plain one and that nothing runs as root.

- `Command`: what to run and how to treat it. `Command::listed` (`shell` false or missing) goes through `parse_command`. `Command::shell` (the panel's No limit mode) takes any text up to 8,000 bytes and runs it with `/bin/bash -c`. `install` and `clean` are set only when the whole text is one plain command, so `npm ci && npm run build` gets the app's env file; `build` is set when any part of the script installs or builds (`script_replaces_build`). `npm_config_yes=false` is not set for shell commands: there `npx` may download.
- `Command::shown`: the first line, at most 200 characters, for error messages; the full text is logged once.

- `parse_command`: at most 200 characters, words split on spaces, only letters, digits and `_@:./=,+%-`; the first word is a program name (an optional `./`, no `=`, no absolute path). No shell reads it, so `&&`, `|`, `$` and quotes are refused rather than passed on as text.
- Refused: an unknown app (404), a Docker app, an app with no source folder, a server without an `apps` user (`apps_user`: uid or gid 0), and an app with a deploy, update, command or build recovery running (`refuse_if_app_task_running`).
- Runs as task `apps.command:<name>` (`COMMAND_TASK_PREFIX`), stopped after `COMMAND_LIMIT` (30 minutes, as builds). A failure sends the `deploy.fail` notification like any other `apps.` task.
- Environment: built from nothing (`exec::run_streaming_as_user`), so no agent secret reaches it. `PATH`, `LANG`, `TERM`, `NO_COLOR`, then the app's env file (it may override those), then `HOME`, `USER`, `LOGNAME`. An install (`is_install`) does not get the app's env file, as in a deploy: `NODE_ENV=production` would make npm skip the devDependencies the build needs. `npm_config_yes=false` makes `npx` fail when the package is not installed, instead of downloading its newest version.
- `replaces_build` (an install, or an argument containing `build`): `ArtifactSnapshot` saves `node_modules` and the build first; a failed command puts them back, a successful one drops the copy. Nothing is restarted. Unless the command starts from an empty `node_modules` (`starts_clean`: `npm ci`), the saved packages are made a real copy first (`separate_modules`), since an install or a generator can rewrite a package file in place.
- `run_in_app` is that snapshot around `execute`, which runs the command and turns anything but exit 0 into an error.
- `BeforeRestart`: the command an admin set to run in an update between the build and the restart (`run_app_update`). `new` checks it with `parse_command` and `apps_user` before the update starts; `run` is `execute`, so it has the same user, environment, time limit and log hiding. It takes no snapshot of its own: the update already holds one.
- `hidden_values`, `hide`: env values of 8 or more characters (each line of a multi-line one, longest first, `NODE_ENV` excepted) are replaced by `[NAME]` in the log, since MCP never returns env values. Best effort: a program can still print part of a value or an encoded one.

## `agent/src/handlers/app_git.rs`

git for panel apps, without running anything from an app's checkout as root.

Root only runs git in a bare mirror it owns (`MIRROR_ROOT/<app>.git`), fetching with its own credentials (the deploy keys in `/root/.ssh`). Everything inside a checkout (fetch from the mirror, pull, clone, status) runs as the checkout's owner. History: root used to run git in apps-owned checkouts with `-c safe.directory=*`, so a hook or `core.fsmonitor` an app (or a compromised dependency) wrote into its own `.git` ran as root on the next pull or update check.

### `MIRROR_ROOT`, `mirror_path`

`/var/lib/vps-panel-git`; an app's mirror is `/var/lib/vps-panel-git/<app>.git`.

### `Owner`, `owner_of`, `owner_for_uid`

`Owner` is the user a checkout belongs to (`name`, `home`, `gid`). `None` means root owns it, and git runs as root. `owner_of(dir)` takes the uid of `dir/.git` (falling back to `dir`) via `symlink_metadata`; `owner_for_uid` maps uid 0 to `None`, and a uid with no passwd entry is `Invalid("no user has uid <uid>")`.

### `OWNER_PATH`

The `PATH` an owner's git gets: `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin` (see `owner_git_argv`).

### `owner_git_argv`

Builds `git <args>` (in `dir` via `-C`) as `owner`. `mirror` is passed as `-c safe.directory=<mirror>`: it is root's repository, which git otherwise refuses to read for another user. For an owner the command is `runuser -u <name> -- env -i HOME=<home> PATH=<OWNER_PATH> GIT_TERMINAL_PROMPT=0 git ...`. `env -i` because `runuser` keeps the caller's environment, and git runs what the checkout says (hooks, `core.fsmonitor`) as its owner: whatever `/etc/vps-panel/.env` gave the agent would have been theirs to read. For `None` it is plain `git` (which then gets `exec::GIT_ENV`).

### `owner_git`, `owner_git_logged`, `logged`

`owner_git` runs the argv with `exec::run`. `owner_git_logged` is the same with the output streamed into the task log; `logged` turns a non-zero exit into `Subprocess` with stderr `<cmd> exited with code <code> (see task log above)`.

### `mirror_lock`

One mirror operation per app at a time (a deploy and an update check can overlap): a process-wide map of app name to `tokio::sync::Mutex`. `update_mirror` and `remove_mirror` hold it.

### `update_mirror`

Fetches `url` into the app's mirror as root, creating it on first use, readable by `group` (the checkout owner's group) and nobody else. Returns the mirror path.

- `MIRROR_ROOT` is ensured with mode `0o711`: traversable, not listable; an owner reaches its own mirror by name.
- `remove_leftovers` runs first.
- No mirror yet (no `HEAD`): any partial directory is removed, then `git clone --bare --config core.sharedRepository=0640 -- <url> <mirror>.tmp-<uuid>`. `core.sharedRepository=0640` gives 0640 files and group-readable directories (git adds g+s), so the owner's group can read what root fetches later too. Then `remote.origin.fetch` is set to `+refs/heads/*:refs/heads/*`, the tree is shared with `group` (`share_with_group`), or with no group chmod'd `0o2750`, and renamed into place. On failure the temp dir is removed and the error goes through `access_hint`.
- Mirror exists: if the origin URL differs from `url` (the Repository URL may have changed on the app page) it is `set-url`; then `fetch --prune origin` (errors through `access_hint`). Mirrors made before `share_with_group` covered every directory are repaired here, the first time they are used: when `shared_with` says no, the task logs `making <mirror> readable for the checkout's owner again` and `share_with_group` runs.

- A login in the URL (`https://user:token@host/...`) never goes into the mirror's config, which the app's user can read. `read_remote` splits it off, git gets it through a credential helper from the environment (`LOGIN_HELPER`), and `keep_login` keeps the full URL in `MIRROR_ROOT/<app>.url` (`0600`, root). `take_logins_out_of_mirrors` does the same at agent start for mirrors made before.

### `access_hint`

Appends `What this usually means: ...` to a fetch or clone error (as `Invalid`), keyed on the error text (lowercased):

- `repository not found` or `does not appear to be a git repository`: GitHub answers "Repository not found" for a private repository it will not admit exists to whoever is asking, so the URL looks wrong when the missing piece is this server's access. The hint: check the Repository URL; for a private repository add this server's public key (SSH keys in the panel, or `/root/.ssh/*.pub`) as a deploy key and use the SSH URL form (`git@github.com:owner/repo.git`).
- `permission denied (publickey)`: the server's SSH key is not authorized; add it as a deploy key, or as a key on the owning account.
- `authentication failed`: over https a token in the URL expires; the SSH form with a deploy key does not.
- An unresolved host (`unresolved_host`): a name with a dot is a DNS problem (`'<host>' did not resolve`). A name with no dot in `git@<name>:owner/repo` is an SSH `Host` alias, and ssh found no block for it. The panel's Generate keypair writes that block into the chosen account's `~/.ssh/config`, while app repositories are always fetched as root, so an alias made for another account (`apps`, a deploy user) is invisible here. The hint says to generate the keypair for user root on the SSH keys page, name it `<host>`, and add its public key as a deploy key.
- Anything else is returned unchanged.

### `unresolved_host`

Reads the name out of ssh's `ssh: Could not resolve hostname <name>: Temporary failure in name resolution`, case-insensitively, up to the next `:` or whitespace. `to_ascii_lowercase` keeps every byte offset, so the match position indexes the original `text`.

### `share_with_group`

Makes everything in the mirror readable by `gid` (the checkout owner's group), and keeps what root's later fetches write that way: group on every entry (`chgrp -hR`, where `-h` changes a symlink itself, never what it points to; root alone writes here), `chmod -R g+rX,o-rwx` (g+r, g+x on directories, nothing for others), and the setgid bit on every directory (`find -type d -exec chmod g+s`), so new refs, objects and packs inherit the group.

Why every directory: `git clone --bare` creates `refs/` and `objects/` before `core.sharedRepository` applies, and only the mirror's top directory used to get setgid. Each ref root fetched later (every push) was then in root's group, and the owner's fetch failed with `upload-pack: not our ref 0000000...`.

### `shared_with`

Whether every entry is already shared with `gid` as `share_with_group` leaves it: one `find` for anything not in the group, a directory without setgid (`-perm -2000`) or an entry without `g+r`, stopping at the first (`-print -quit`).

### `owned_by`

`pub(crate)`, unix: true when `find` finds no entry under `path` with another uid. A missing path counts as owned (the find fails and the result is not "found something").

### `remove_leftovers`

A clone killed half-way (the update check's timeout) leaves its `<app>.git.tmp-*` temp dir in `MIRROR_ROOT`; these are removed before each mirror operation.

### `root_git`

Runs git as root, streamed into the task log when there is a task.

### `mirror_url`

The URL the mirror was made from, if the mirror exists: the login file `<app>.url` first, else the mirror's `origin`. Both are root-owned, so it is the URL root chose, not one an app wrote.

### `trust_mirror`

Lets the owner read root's mirror. git refuses a repository another user owns ("dubious ownership") unless `safe.directory` lists it, and a fetch from a local path runs upload-pack in a child process that drops `-c` options, so the entry has to be in the owner's own git config (`git config --global --add safe.directory <mirror>`, as the owner, skipped when the mirror or `*` is already listed). Without it every update check and pull failed with "ownership blocked". With no owner (root) there is nothing to do: root owns the mirror.

### `point_origin_at_mirror`

Points the checkout's `origin` at the mirror, as the checkout's owner, after `trust_mirror`: `set-url` when an origin exists, else `add`; nothing when it already points there.

### `remove_mirror`

Removes the app's mirror under `mirror_lock`.

### `head_commit`, `is_commit`, `short_commit`

The full commit a checkout is on (`git rev-parse --verify HEAD`, as its owner), only when it is 40 to 64 hex characters (`is_commit`); `None` otherwise. `short_commit` is the first 7.

### `roll_back`, `put_back`, `Rollback`

Puts a checkout back on the commit it was on before a failed update. `Unmoved`: no commit was remembered, or HEAD is still on it. `PutBack`: it is back. `Stuck`: it could not be done, the log says why and the checkout stays on the new commit. `sentence()` is what the update's error adds for each. Because HEAD is back, the app is behind its repository again, so the update stays offered and Update all does not skip it; and the restored build finds the files of its own commit (for example its list of database migrations).

`put_back` runs everything as the checkout's owner:

1. A file the old commit has and the new one removed must not exist now: one written since is not git's, and it is not overwritten. When the new commit ignores it (a generated file) it is moved to `.git/vps-panel-set-aside` and the log names it; otherwise the rollback is refused (`Stuck`).
2. Files the update changed and the install or build then rewrote (a lockfile, say) are first put back to the new commit's version. Paths go literally (`--literal-pathspecs`), 200 per call.
3. `git reset --keep <commit>`: moves the branch, changes only the files that differ between the two commits, and stops rather than lose a local modification.

Files git does not hold (`.env`, uploads, build output) are never listed, moved or deleted, and a tracked file changed on the server that the update did not touch keeps its change, as with `pull --ff-only`.

### Tests

- `a_rolled_back_checkout_is_on_the_old_commit_and_keeps_what_is_not_in_git`: a real upstream and clone. After the rollback the old files are back (also one the new commit removed), the new migration file is gone, a lockfile the install rewrote is the old commit's, `.env`, an upload and a local change stay, the branch is still checked out, the checkout is 1 behind, and pulling again works.
- `a_checkout_that_did_not_move_is_left_alone`, `a_rollback_never_overwrites_a_file_git_does_not_hold` (nothing changes when it is refused, nor for a commit that does not exist), `only_a_full_commit_id_is_a_commit`.
- `an_unknown_host_alias_points_at_roots_ssh_config`: Generate keypair writes `Host <name>` into the chosen account's `~/.ssh/config`; pick any account but root and the mirror clone, which runs as root, never sees it, and ssh looks the alias up in DNS instead. The hint must say so (mentions `/root/.ssh/config`, the alias and "deploy key") rather than leave a name resolution error. A real host name that does not resolve (`githbu.com`) is a different problem: it gets "did not resolve" and no `/root/.ssh/config`.
- `the_unresolved_name_is_read_out_of_ssh_s_message`.
- `owner_commands_drop_to_the_owner`: pins the exact `runuser ... env -i ...` argv, that `-i` sits at index 4 so the agent's own environment (its `.env`) does not reach the owner, that a root checkout is plain `git -C`, and that `safe.directory=*` never appears.
- `spare_group()`: a group the test may hand files to: any gid (`4242`) as root, else one of the user's supplementary groups; `None` skips the test.
- `refs_fetched_later_stay_readable_by_the_owner_group`: the live failure. A mirror shared the old way (setgid on its top directory only) got every ref root fetched later in root's group, so the owner's fetch died with "not our ref 0000...". The test shows `shared_with` spots it, `share_with_group` repairs it, and later fetches stay in the owner's group with g+r.
- `one_foreign_file_inside_git_is_not_owned`: `owned_by` is false when a single file (`index`) has another uid, true for a missing path.

## `agent/src/handlers/app_update_queue.rs`

Update all: one queue of app updates, run one after another so two builds never compete for the CPU, the disk or a shared dependency cache.

Update all puts every app the panel manages in the queue. For each one the worker first checks for something new (new commits, or a newer image on the registry) and updates only the apps that have it. A single Update click made while the queue runs joins it (`apps::update` calls `join`) and is updated without the check, as a single click always is. Each update runs as the app's own `apps.update:<name>` task, so its log, its lock and its failure alert are the same as a single update's; the queue's task lists what happened to each app. The queue lives in memory: an agent restart drops what was still waiting (the queue's task then shows as interrupted).

### `QUEUE_TASK_KIND`

`apps.update-all`: the queue's own task; its log says what happened to each app.

### `Entry`

`name`, and `force`: update whatever the check would say (a single Update click that joined the queue). Update all itself only updates an app with something new (`force: false`).

### `Current`

The app being worked on: `name`, `step` (`"checking"` or `"updating"`), `task_id` (the app's own update task, once it started).

### `Outcome`

`name`, `result` (`"updated"`, `"up_to_date"`, `"failed"` or `"skipped"`), `detail`, `task_id` (the app's own update task, when one ran).

### `Queue`, `QueueView`, `queue`, `view`

`Queue` is the in-memory state: `running`; `task_id` (the running queue's task, else the last run's); `current`; `waiting`; `done` (what the current, or last, run did so far, in order). `queue()` is a process-wide mutex that recovers from poisoning. `QueueView` is the JSON form, with `waiting` as names.

### `get`

`GET /apps-update-queue`: the current `QueueView`.

### `AddBody`, `Added`, `add`

`POST /apps-update-queue`: check the apps one at a time and update each one that has something new. Joins a queue that is already running. `AddBody.names`: the apps to check and update; empty means every app the panel manages. Each named app must pass `validate_name` and be a managed app (`<name> is not an app the panel manages`); no apps at all is `there are no apps to update`. `Added.task_id` is the queue's task; `Added.added` lists the apps this call put in the queue (the others were in it already).

### `clear`

`DELETE /apps-update-queue`: takes the apps still waiting out of the queue, recording each as `skipped` / `taken out of the queue`. The one being checked or updated finishes.

### `join`

The single Update of `name` (`apps::update`) while the queue runs: it waits its turn in the queue instead of building next to the queue's update. Returns the queue's task id, or `None` when no queue runs (the single update then runs on its own). If the queue is checking or updating that very app it is a `Conflict` (`Update all is checking or updating <name> right now - wait for it to finish`). An app already waiting gets `force = true`; otherwise it is appended with `force = true`. The queue's task log gets `<name>: Update was clicked for it - it waits its turn in this queue`.

### `panel_apps`

Every app with a `panel.db` row (`SELECT name FROM apps ORDER BY name`).

### `enqueue`, `push_new`

`enqueue` puts the entries not already waiting or in progress at the end of the queue (`push_new`) and starts the worker when none runs; returns the queue's task id and the names added. A new run clears `done` first, creates the `apps.update-all` task, marks the queue running and spawns `work`.

### `next`

Takes the next app off the queue and marks it in progress (`step: "checking"`). `None` means the queue is empty: it is marked stopped (`running = false`, `current = None`) in the same step under the same lock, so an app added from then on starts a new run instead of joining a worker that is about to exit.

### `work`

The worker: logs `Update all: checking the apps one at a time and updating each one that has something new`, then for each entry logs `<name>: checking`, runs `run_one`, logs `describe(outcome)` and records it; finally logs the `summarize` line and finishes the task successfully only if nothing failed.

### `Check`

`Behind(String)`: something new, with how it is new; `UpToDate`; `NotFromGit`; `Failed(String)`.

### `run_one`

For one entry: skipped when the app no longer exists (`apps::lookup_app`) or when one of its tasks is already running (`apps::running_app_task`, `a <what> of it was already running`). Forced entries skip the check (`Update was clicked for it`); others run `check`, and only `Behind` continues. Then `apps::prepare_update` (its error is a failure), an `apps.update:<name>` task is created, `current` switches to `step: "updating"` with that task id, the queue log says `<name>: <why> - updating (its log: task <id>)`, and the job runs. On failure the reason is the app task's last `error: ` log line, else `the update failed`.

### `check`

Does the app have something new? Docker apps from a registry (a Docker app with no `build`) ask the registry through `docker_apps::image_status` (`update_available`: `Some(true)` is `a newer <image> is on its registry`, `Some(false)` up to date, `None` a failure with the registry's error or `the registry did not say`). Node apps and Docker apps built from Git fetch their repository through `apps::git_status`, judged by `git_check`.

The first check of an app waits for its repository to be copied here, up to 30 minutes (`CHECK_LIMIT`), instead of skipping it.

### `git_check`

No repo: `NotFromGit`. An error: `Failed`. `behind == 0`: up to date (whatever `ahead` is). Behind and ahead: `Failed` with `it has <ahead> local commit(s) the repository does not, so the <behind> new one(s) cannot be pulled (a pull only fast-forwards)`. Otherwise `Behind("<behind> new commit(s)")`.

### `describe`, `summarize`

`describe` is the per-app log line `<name>: updated|up to date|FAILED|skipped - <detail>`. `summarize` is the closing log line and whether every app came through (nothing failed): `finished: N updated, N up to date, N skipped, N failed`, plus the failed names in parentheses. `unreported` makes one notification of the apps that failed before their own task began; the others report themselves.

### Tests

- `an_app_already_waiting_or_in_progress_is_not_queued_twice`: with `api` in progress and `web` waiting, only `blog` is new and goes to the end.
- `an_empty_queue_stops_in_the_same_step`: the `next` that finds the queue empty also clears `running` and `current`.
- `git_status_decides_what_is_updated`: pins every `git_check` branch, including that ahead-only is up to date and ahead plus behind is a failure.
- `the_summary_names_the_apps_that_failed`.

## `agent/src/handlers/apps.rs`

Node apps deployed and run by the panel (Docker apps share most of this file and delegate to `docker_apps.rs`): listing and drift detection, the staged deploy (`create` / `run_deploy`), updates, start/stop/restart/delete, the app's env file and its project `.env*` files, the entrypoint, routing onto a `/domains` slot, and the build snapshots that let a failed or interrupted install or build be undone. Every app is a `vps-app-<name>.service` unit running as user `apps`, its variables in `/etc/vps-panel/apps/<name>.env`, its code (Node, or Docker built from Git) in `/srv/apps/<name>`, its vhost (when it has its own) in `/etc/nginx/sites-available/<subdomain>` whose first line is the marker `# vps-app:<name>`.

### `symlink`

Unix `std::os::unix::fs::symlink`; elsewhere an `Unsupported` error (`symlink only supported on unix`). Used to enable an app vhost.

### `CreateApp`

The body of a deploy request (`create`), from the panel form and from the MCP `apps.create` tool.

- `name`, `source_dir`, `port`, `subdomain`, `issue_ssl`, `skip_dns_check` (default false).
- `exec_start`: `None` keeps the existing unit's `ExecStart` on a re-deploy, and means `/usr/bin/npm start` for a new app. The panel form always sends it; an MCP re-run that omits it no longer resets a custom entrypoint.
- `env`: `None` keeps the existing EnvironmentFile on a re-deploy (empty for a new app); `Some(..)` replaces the file. History: an MCP re-run that omitted `env` used to wipe every variable.
- `repo_url`: optional git repo to clone into `source_dir` before the deploy steps run. When present the task pulls the code first (and `npm ci` if a lockfile is present), then continues with the normal vhost/unit/SSL flow. Lets operators deploy straight from a GitHub URL instead of rsync-ing code onto the box by hand.
- `step`: which subset of the deploy pipeline to run for this request. `"pull"`: git clone / git pull only. `"install"`: `npm install` / `npm ci` only. `"build"`: `npm run build` only (skipped if there is no build script). `"deploy"`: write unit + vhost + start + SSL only. `"all"` or `None`: the backwards-compatible full pipeline. This lets the panel show 4 buttons (Pull / Install / Build / Deploy), each a separate task, so the operator can iterate per stage.
- `runtime`: `"node"` or `"docker"`. `None` means what the app already is (docker when `/etc/vps-panel/apps/<name>.docker.json` exists), else node. An app never switches runtime on a re-deploy: delete it first (`resolve_runtime`).
- `docker`: Docker apps only: image, container port, kept folders, limits. `None` on a re-deploy keeps the saved settings (`docker_apps.rs`).

### `EnvKv`

One `key` / `value` variable.

### `AppRow`

One app as `list` and `get` return it.

- `active` / `sub`: the unit's `ActiveState` / `SubState`.
- `kind`: `"panel"` = managed by this panel (a `vps-app-*.service` unit exists, and optionally a row in `apps`). `"external"` = a folder under `/srv/apps` that the panel did not create (a manual deploy produces these).
- `source_dir_state`: `"missing"` (source_dir does not exist on disk), `"empty"` (exists but has no entries), `"populated"` (at least one entry), `"none"` (a Docker app from a registry, which has no source folder). Lets `/apps` show a "folder empty" warning so the operator can spot an app whose code was wiped (for example by the delete-with-wipe flow) but whose panel-side row is still around.
- `runtime`: `"node"` or `"docker"`.
- `image`: Docker apps from a registry: the image reference they run, as entered.
- `docker_build`: a Docker app built from the Dockerfile in its Git checkout (`/srv/apps/<name>`) instead of pulled from a registry.

### `APPS_BASE_DIR`, `looks_like_app_name`

`/srv/apps`. `looks_like_app_name` accepts a non-empty name not starting with `.` made of ASCII alphanumerics, `_` and `-`; it filters the drift scan in `list`.

`/srv/apps` belongs to `root:apps` and `apps` cannot create or rename anything in it; each app's folder belongs to `apps` (see `handlers/apps/folder.rs`).

### `PatchEnv`, env-file request and response types

- `PatchEnv { env }`: the body of `patch_env`.
- `EnvFileEntry`: one `.env*` file discovered inside an app's source directory. `path` is relative to the source dir, forward-slashed (e.g. `.env.local` or `apps/web/.env`); `abs_path` the absolute on-disk path, for display; `size`; `content`, the file body, empty when `too_large` is set; `too_large` is set when the file exceeds the inline cap (`ENV_FILE_MAX_INLINE`), and the UI then shows it read-only.
- `EnvFilesResp { source_dir, files, truncated }`: `truncated` is true when the scan hit the result cap (`ENV_SCAN_MAX_RESULTS`) and stopped early.
- `SaveEnvFile { path, content, restart }`: `path` is a relative path under the source dir whose final segment (the file name) must start with `.env`.
- `SaveEnvFileResp { ok, restarted }`: `restarted` is the systemd unit that was restarted, if any; `None` when `restart` was false or no unit exists for the app yet (e.g. before the first deploy).
- `DeleteEnvFile { path, restart }`: `path` is a relative `.env*` path under the source dir, validated identically to save so it cannot escape the folder.
- `SetEntrypoint { exec_start }`, `SetEntrypointResp { ok, restarted }`.

### `VPS_APP_PREFIX`

`vps-app-`, `pub(crate)`: app units are `vps-app-<name>.service`.

### `.env*` scan limits

Project `.env*` scanning (`list_env_files`) recurses the source dir but never descends into dependency or build output (which can hold thousands of fixture `.env` files), caps depth and total results, and only inlines reasonably sized files:

- `ENV_SCAN_IGNORE_DIRS`: `node_modules`, `.git`, `.next`, `.turbo`, `.cache`, `.svelte-kit`, `.nuxt`, `.vercel`, `.output`, `dist`, `build`, `out`, `coverage`, `vendor`, `target`.
- `ENV_SCAN_MAX_DEPTH` `4`, `ENV_SCAN_MAX_RESULTS` `50`, `ENV_FILE_MAX_INLINE` `256 * 1024` bytes (read cap), `ENV_FILE_MAX_WRITE` `1024 * 1024` bytes (largest body `save_env_file` accepts).

### `list`

Every app the panel deployed, plus folders under `/srv/apps` it did not.

1. `systemctl list-units --type=service --all ... vps-app-*.service` gives `(name, ActiveState, SubState)` triples (columns: unit, load, active, sub), names filtered through `app_name_of_unit`.
2. `list-units` only has the units systemd keeps in memory, and it drops a unit that is stopped and disabled: an app after Stop, one taken off its domain, a deploy that did not come up. Those used to leave the list (a Docker app) or turn into an "external" folder with no controls (a Node app). So the unit files on disk (`app_units_on_disk`) are added too: the unit files are every app the panel deployed. Their state comes from `systemctl show`, defaulting to `inactive` / `dead`.
3. Each unit becomes a `kind: "panel"` row from `lookup_app`, `docker_apps::read_config`, `docker_fields` and `source_dir_state_for`.
4. Drift detection: every folder under `/srv/apps/` that is not already represented by a panel-managed unit (by name or by source dir) is listed as `kind: "external"`. This matches the manual deploy procedure (each folder = one app), so admins see hand-rolled apps alongside panel-deployed ones. Its state comes from `external_service_status`, its folder from `classify_dir`, runtime `node`.

Rows are sorted by name.

### `app_name_of_unit`

`vps-app-<name>.service` to `<name>`, but only for a name the panel could have deployed (`validate_name`). So `vps-app-.service`, the drop-in directory `vps-app-.service.d`, `*.bak` copies and names with capitals are not apps (test `app_units_are_recognised_by_name`).

### `app_units_on_disk`

Names of the app units installed as regular files in `/etc/systemd/system`, loaded or not.

### `runtime_label`, `docker_fields`

`docker_fields` gives `(runtime, registry image, built from Git)` for an app's row: no Docker config is `("node", None, false)`; a spec with `build` is `("docker", None, true)`; otherwise `("docker", Some(image), false)`.

### `source_dir_state_for`

A Docker app from a registry keeps its data in named volumes and has no source folder (`"none"`). One built from Git has its checkout like a Node app. An empty recorded path is `"missing"`; otherwise `classify_dir`.

### `external_service_status`

Best-effort lookup of an external app's systemd state. The manual deploy procedure names the unit `<app>.service` (no `vps-app-` prefix). If no matching unit exists it returns empty strings, so the UI can render a muted dash. `systemctl show` on a non-existent unit returns `LoadState=not-found` with `ActiveState=inactive`; that is treated as "no unit" rather than "inactive".

### `GitStatus`

- `has_repo`.
- `behind`: number of commits the local checkout is behind its upstream tracking branch (how many a `git pull` would apply). `0` = up to date.
- `ahead`: commits ahead of upstream (local-only commits), so the UI can warn that a plain `git pull --ff-only` will not work.
- `current_sha` / `upstream_sha`: short SHAs of HEAD and of the upstream tip, for display.
- `error`: set when the fetch or compare failed (no network, no upstream tracking branch, SSH key not added to the deploy keys, etc.). The UI then shows a muted "couldn't check" instead of pretending everything is fine. Note it can be set together with real `behind` / `ahead` counts from the last successful fetch.

### `git_status`

A fast `git fetch` plus `HEAD...@{u}` comparison for the panel's `/apps` page. The panel runs the per-app checks in parallel, so this handler should return quickly. It is also the check `app_update_queue::check` uses.

- The checkout is `source_dir/.git` (or `/srv/apps/<name>/.git` without a recorded dir); none means `has_repo: false`.
- Network fetch as root into the app's mirror (root's deploy keys), then everything in the checkout as its owner (see `app_git.rs`). `normalize_checkout_owner` runs first, for an app the panel manages only: a folder it did not make is read, not fetched for and not handed over, and `error` says so.
- The URL is `fetch_url`. None: error `no Repository URL: set it on the app page so the panel can check for updates`. Root fetches it, so it gets the same `check_repo_url` as a deploy or update.
- `app_git::update_mirror_within` is capped at 15 s (`PAGE_CHECK_LIMIT`) so a dead remote cannot hang the `/apps` page (`git fetch timed out after 15s`). The first copy of a repository goes on in the background for up to 30 minutes, and the page says it is being copied. `check_git` is the same check with another limit, for Update all; on success the checkout's origin is pointed at the mirror and the owner runs `git fetch --quiet origin`. Failures are `git fetch failed: <e>`.
- No `@{u}`: when the branch the app follows is gone from the repository the error names it, else `no upstream tracking branch (HEAD doesn't track a remote)`. The fetch prunes, so a deleted branch is noticed.
- The comparison starts from the commit that runs (`running_commit`), not from HEAD, when the two differ: a Docker app's image keeps the commit it was built from, a Node app's is written down when a rollback could not move the checkout. So an update that did not go live stays offered.
- `git rev-list --left-right --count <running>...@{u}` prints `<ahead>\t<behind>`: HEAD on the left, upstream on the right per the `...` syntax.

### `get`

One app:

1. The panel-managed path: a row in the `apps` table or a `vps-app-*.service` unit file on disk; `lookup_app` covers both (its DB lookup plus the unit-file fallback). State from `systemctl show`.
2. Not panel-managed: if `/srv/apps/<name>/` exists it was detected by `list`'s drift scan as an `external` app, and the operator now wants its detail page (e.g. to recover it with the staged deploy buttons).
3. Neither panel-managed nor on disk: `NotFound`.

### `create`

`POST` deploy: validates, then runs `run_deploy` as task `apps.create:<name>`.

- `name` via `validate_name`; `subdomain` via `is_safe_subdomain` and `names::refuse_taken_name`; `port` from 1024 to 65535 (`check_port`), except 10000, which is the panel itself.
- `source_dir` via `validate_source_dir`: it is rendered verbatim into `WorkingDirectory=` and `ReadWritePaths=` (the same injection risk as `exec_start`) and handed to `chown -R` as root.
- SECURITY, `exec_start` passes `validate::clean_exec_start` (one plain command, see there), here and again in `run_deploy` for the one kept from an existing unit, and `source_dir` must also be `validate::is_unit_path`. It is rendered verbatim into the unit's `ExecStart=` line (`AppServiceTemplate` uses askama `escape="none"`). A newline or CR in the value would let a caller append extra `[Service]` directives, for example `User=root` (systemd applies last-wins, overriding the template's `User=apps`) plus an `ExecStartPre=` payload, turning a deploy into RCE as root the moment the unit is enabled. Any control character is rejected before the value can reach the template, and an empty one is refused. The endpoint is reachable through the public MCP `apps.create` tool and any panel session, so the agent is the enforcement point.
- `env` keys via `validate_env_keys`: keys become lines of a systemd EnvironmentFile, and a newline or `=` in a key would inject extra variables.
- Docker (`resolve_runtime` says docker): a given spec is normalized and validated (`docker_apps::normalize_spec`, `validate_spec`), and must have a port for the `deploy` and `all` steps (`require_port`); an existing Docker app may omit it; a new one without it is `a new Docker app needs its image and container port`.
- `refuse_if_app_task_running` before the task is created. The task resolves the ACME email (`ssl::resolve_acme_email`), logs `done` or `error: <e>`.

### `validate_source_dir`

Empty (a Docker app from a registry has no folder), or an absolute path with no control characters and no `..` segment (test `source_dirs_that_would_reach_the_unit_file`: a relative path, `\nUser=root`, `/../../etc`, a trailing `\r` are refused).

### `resolve_runtime`

`"node"` or `"docker"` for a deploy request. An app keeps the runtime it was deployed with: the other runtime's unit would replace it but leave its files (a build, volumes) behind, so switching means delete plus deploy. `None` means docker for an existing Docker app, else node; an unknown value is `unknown runtime ... - expected node or docker`. Asking for node on a Docker app, or docker on an app that has a unit but no Docker config (a Node app), is a `Conflict` telling the caller to delete it first.

### `run_deploy`

The deploy task. Docker requests go to `docker_apps::run_deploy`, boxed: the Docker deploy's future is large, and inlined into this one it overflowed a 2 MiB thread stack in debug builds. For Node, in order:

1. Steps. `step` `None` or `"all"` runs everything, matching the behaviour before stages existed; each stage can be invoked on its own from the panel's four-button UI. Anything else is `unknown step '<step>' - expected pull / install / build / deploy / all`.
2. When deploying, `port_held_by_other` is checked first, so the deploy fails before pull, install or build touch the tree, not after them.
3. Pull (`do_pull`): `pull_source` (git clone or pull through the mirror, then chown to the `apps` user). A URL is required only when the step is `pull` on its own.
4. Snapshot: install and build replace the `node_modules` and build output the running app starts from. They are saved first (`ArtifactSnapshot::take`, only when the source dir exists; before the pull, so the commit of an existing checkout is remembered too) and put back with the checkout if either stage fails, so a registry blip or a broken commit never leaves the app unstartable. A failed pull changed nothing and discards the snapshot; so does success.
5. Install (`do_install`): needs the source dir (`source_dir does not exist: <dir> - run Pull first`). The tree is made apps-owned BEFORE npm runs (`run_npm` drops to the `apps` user) so install lifecycle scripts can still write `node_modules`; the chown after the stage is a backstop. `npm ci --no-audit --no-fund` with a `package-lock.json` the repository has, else `npm install --no-audit --no-fund` with a `package.json`, else skipped (`install_packages`). The chowns run only when `apps_uid != 0`.
6. Build (`do_build`): `npm run build` only if `package.json` defines `scripts.build`, chowned before and after. The app's variables reach the build, since `NEXT_PUBLIC_*` and anything `next.config` reads are baked in at build time: the request's `env` when it carries one, else the env file already on disk (`build_env_for`).
7. Everything after this is the DEPLOY stage; the lighter stages return here, so the unit and vhost are not validated when the operator just wanted Pull, Install or Build.
8. Deploy: the source dir must exist; the port and the name are checked again; unless `skip_dns_check`, `dns_resolves_locally` is only a warning (`dns check warning: ... (continuing)`).
9. `write_deploy_env`; `exec_start` is the request's, else `existing_exec_start`, else `/usr/bin/npm start`.
10. The unit is rendered from `AppServiceTemplate` (`user: "apps"`) and written `0o644`. A failure below removes the unit only if this deploy created it (`unit_existed`): on a re-deploy it is the existing app's unit (`rollback_unit`).
11. `daemon-reload`, `enable`, then `restart` (through `app_systemctl`), not start: on a re-deploy the unit is already running and must pick up the new unit file and build.
12. `verify_app_up` with `BIND_WAIT` (45 s): the app gets up to 45s (45 seconds) to bind (TypeScript compile-on-start, first-run DB migrations, `npm start` overhead), then `APP_STABLE_SECS` without systemd restarting it. On failure the journal tail (80 lines, `log_journal_tail`) goes into the task log so the reason (crash trace, missing env, port mismatch) is visible in `/tasks` without shell access.
13. `publish_vhost`, then `drop_stale_app_vhosts`.

A failure from step 9 on goes through `PreviousVersion::undo_deploy` (see `handlers/apps/previous.rs`). On a redeploy the unit, the env file, the build, the packages and the checkout that ran before are put back and started. A first deploy, or one that was already broken, has nothing to go back to: the app is stopped and disabled, and its unit and settings stay for a fixed re-run once the unit was started. The start command, the source folder, the name and the port are checked before anything is changed.

### `drop_stale_app_vhosts`

`pub(crate)`. Removes the vhosts this app wrote (first line `# vps-app:<name>`) for other names than `keep`: a redeploy onto another subdomain left the old one enabled, proxying its name to a port the app no longer has (and to whichever app took that port later). Uses `remove_app_vhost`.

### `write_deploy_env`

`pub(crate)`. The deploy's EnvironmentFile (`/etc/vps-panel/apps/<name>.env`): the request's variables replace the file, none keeps it (an empty one for a new app). Owned `root:apps`, mode `0640`, directory `0o750`. `docker`: the file is for `docker run --env-file`, not a unit (see `render_app_env`). `kept_is_for_systemd`: a file that is kept was written for a unit (see `unit_env_to_docker`), so a Docker deploy rewrites it for docker (logged as keeping the variables, written the way docker reads them; untouched when the conversion changes nothing). The chown to `0:apps_gid` is skipped when `apps_uid == 0`. It returns the exact bytes it wrote, or none when the file was kept, for `PreviousVersion`. This and `patch_env` hold `agent_env::env_lock()` from reading the file to writing it.

### `publish_vhost`

`pub(crate)`. The last deploy stage, once the unit is up: the app's own vhost (unless a `/domains` site already routes the name) and its certificate.

- If the operator already provisioned a port-mode site under `/domains` for this subdomain (file `/etc/nginx/sites-available/site-<domain>`), the HTTP routing slot exists: proxy_pass, the SSL block and the ACME helper are all wired up. No duplicate app vhost is created; the systemd unit binding `127.0.0.1:<port>` is enough for traffic to flow.
- Otherwise the vhost is rendered from `AppVhostTemplate` (SSL on when `/etc/vps-panel/certs/<subdomain>/fullchain.pem` exists, key `privkey.pem`, webroot `nginx_template::ACME_WEBROOT`), written `0o644` to `sites-available/<subdomain>` and symlinked into `sites-enabled` if not yet linked.
- `put_vhost` writes, links, runs `nginx -t` and reloads. When any of that fails it puts back the vhost and the link as they were (or removes a new one), reloads nginx again, and the deploy fails, which brings the previous version back. The HTTPS version of the vhost goes the same way, but a failure there only leaves the app on HTTP.
- The name is checked again first (`names::refuse_taken_name`), so a file another program or person made under that name is never replaced.
- SSL: issued only when `issue_ssl`, no cert exists yet, and no site owns the slot. SSL is owned by the site under `/domains` when the operator picked an existing slot, so it is skipped even if the API caller asked for it; otherwise the agent would race the site for the same cert path. The `/domains` UI is the single place to manage SSL for that subdomain. Issuance (`ssl::issue_for`, instant-acme) failing is only logged (`vhost remains on HTTP`); on success the vhost is rewritten with SSL, tested and nginx reloaded.

### `pull_source`

`pub(crate)`. The deploy's pull stage: clone `repo_url` into an empty `source_dir`, or pull an existing checkout, through the app's mirror (`app_git.rs`), then hand the tree to the `apps` user (`chown -R apps:apps`). No URL is an error only when `required` (a Pull on its own, `pull step requires a repo_url`); otherwise the stage is skipped.

- The URL is trimmed and must pass `check_repo_url`.
- Root fetches into the app's mirror; the checkout is only ever touched by its owner: the existing checkout's owner (after `normalize_checkout_owner`), or the `apps` user for a new clone.
- Existing checkout: point origin at the mirror and `pull --ff-only` as the owner.
- New clone: a non-empty folder that is not a git checkout is a `Conflict` (`refusing to clone over it`); the folder is created if missing. The owner clones into it, so it must own the empty folder (`chown_blocking` to `apps`). Then `trust_mirror` and `git clone --no-hardlinks <mirror> <source_dir>` as the owner.

### `check_repo_url`

A Repository URL root's git may be given: `is_safe_git_url` (else `refusing repo URL ... - must be https://... or git@...:...`), and not the alias-as-user mistake (`misused_alias_hint`). That mistake is writing the SSH config Host alias as the user (`<alias>@github.com:...`) instead of as the host (`git@<alias>:...`). GitHub, GitLab and Bitbucket all require the SSH user to be `git`; anything else fails with a confusing "Permission denied (publickey)" because the username never reaches the public-key auth phase.

Test `repository_urls_root_may_fetch`: accepted are `https://github.com/owner/repo.git`, `git@github.com:owner/repo.git`, `git@my-alias:owner/repo.git`, `ssh://git@gitlab.com:2222/owner/repo.git`, `https://user@github.com:443/owner/repo.git`; refused are the empty string, `/root/repo`, `file:///root/repo`, `ext::sh -c id`, `git://host/repo`, `my-alias@github.com:owner/repo.git`.

The URL in a message or a log is always shown without its login (`app_git::shown_url`).

### `misused_alias_hint`

Detects a URL of the form `<word>@<host>:<path>` where `<host>` is a well-known git provider (`github.com`, `gitlab.com`, `bitbucket.org`, case-insensitive) and `<word>` is anything other than `git`, and returns an actionable error: if `<word>` is a Host alias from `/root/.ssh/config`, the correct form is `git@<word>:<path>` (alias in the host position, not the user). `None` for any URL the agent should hand to git as is. Only the scp-like form has the SSH user before the first `@`, so any URL containing `://` is skipped: in `ssh://git@gitlab.com:2222/owner/repo` and `https://user@github.com:443/...` the colon starts a port, and both used to be refused as a misplaced alias.

### `is_safe_git_url`

Refuses anything that does not look like a normal git remote URL. Allowed: `https://`, `http://` (lab use only), `ssh://`, and the `user@host:path` SSH shorthand, where user and host are letters, digits, `.`, `_` and `-` (not starting with `-`) and the path is not empty and starts with neither `-` nor `:`. Refused: empty or longer than 1024 characters, anything starting with `-` (git would read it as an option such as `--upload-pack=`), `file://`, transport prefixes such as `ext::` and `fd::`, raw paths, any whitespace or control character, and `;` `|` `&` `$` backtick or backslash. The shorthand used to be "has `@` and `:`", which also let `file:///root/x@y:`, `ext::...@y:` and `--upload-pack=...@y:` through to root's `git clone`. The mirror clone also passes `--` before the URL.

### `NPM_STEP_LIMIT`

How long one npm step (install, build) of a deploy or update may run: `docker_apps::BUILD_TIMEOUT_SECS`, the same as a Docker build. A `build` script that watches for changes (`next dev`, `tsc --watch`) never ends: its task ran until the agent restarted, and until then every later deploy or update of the app was refused (`refuse_if_app_task_running`).

### `stream_subprocess`

Runs a subprocess with `exec::run_streaming_limited` and streams every line of stdout/stderr to the task log. A non-zero exit is `Subprocess` (`<cmd> exited with code <code> (see task log above)`): the caller's `?` aborts the deploy flow and `TaskHandle::drop` marks the task as failed. `what` names the step in the log when it is stopped after `limit`, with everything it started: the log gets `=== <what> was still running after <N> minutes and was stopped ===` and the error explains that a script that keeps running (a dev server, a build in watch mode) never finishes and has to exit when it is done.

### `run_npm`

Runs an `npm` subcommand (install or build) for a deploy or update as the UNPRIVILEGED `apps` user instead of root.

`npm ci` / `install` execute the repo's preinstall / postinstall / prepare lifecycle scripts, and `npm run build` executes the repo's build script: arbitrary code from the cloned repository. Previously these ran as the agent's identity (root), so any repo (deployable through the panel or the public MCP `apps.create` / `apps.update` tools) was root RCE. The command runs directly as `apps` (`exec::run_streaming_as_user`, no shell and no sudo), with an environment built from nothing (`step_env`: `PATH`, `LANG`, `TERM`, `HOME` from `home_for`, `USER`, `LOGNAME`). The caller chowns the source tree to `apps:apps` FIRST (`give_to_apps`) so the unprivileged npm can still write `node_modules` and the build output. `umask 022` keeps `node_modules/.bin` world-executable so the app's systemd unit (`User=apps`) can run them.

It runs as root ONLY when no `apps` user exists (`apps_uid == 0`), so minimal boxes without that account still deploy.

`app_env` is added for this npm run only. Callers pass the app's variables for `npm run build` and nothing for install: a `NODE_ENV=production` in the app's env would make `npm ci` skip devDependencies the build needs. Keys are re-checked with `is_valid_env_key` (an invalid one is silently left out). The step's name for the log (`npm ci`, `npm run build`) comes from `npm_step_name`, and the run is capped at `NPM_STEP_LIMIT`.

### `npm_step_name`

The npm arguments after `--prefix <dir>`, without options: `["--prefix", dir, "run", "build"]` becomes `run build` (test `npm_steps_are_named_without_their_options`).

### `rollback_unit`

`pub(crate)`. Removes a unit file and runs `daemon-reload`.

### `APP_UNIT_DROPIN_DIR`, `APP_UNIT_DROPIN`, `APP_UNIT_DROPIN_BODY`, `ensure_app_unit_defaults`

The drop-in `/etc/systemd/system/vps-app-.service.d/10-vps-panel-start-limit.conf` sets `StartLimitIntervalSec=300` and `StartLimitBurst=5` in `[Unit]`. systemd applies a `vps-app-.service.d` drop-in to every `vps-app-*.service`. The unit restarts on failure after 2 s, too slowly for systemd's default start limit (5 starts in 10 s) to ever trip, so an app that crashed on boot restarted forever; after 5 starts in 5 minutes the unit now stays failed. Panel actions run `systemctl reset-failed` first (`app_systemctl`), so Start / Restart / Update always go through. (This explanation is also written into the file itself, as `#` lines of the body string.)

`ensure_app_unit_defaults` installs it at every agent start, so existing boxes pick it up on their next update without any unit being re-rendered. No-op when the file is already current; on a write failure it only warns; after writing it runs `daemon-reload`.

### `app_systemctl`

`pub(crate)`. `systemctl <args> <unit>` for an operator action on an app unit (Start, Restart, Update, env and entrypoint saves). Clears the unit's failed state and start-rate counter first (`reset-failed`), so the crash-loop limit above never refuses an action the operator asked for.

### `unit_prop`, `unit_restarts`

`systemctl show -p <prop> --value`, empty on error; `unit_restarts` parses `NRestarts`.

### `APP_STABLE_SECS`

`10`: seconds a restarted app must stay up, with no automatic restart, before a deploy or update counts as done.

### `verify_app_up`, `Readiness`, `verify_unit_up`

Did the unit really come up? `systemctl restart` returns as soon as a `Type=simple` process is spawned, so an app that dies 100 ms later still "restarted", and one TCP connect can reach a process about to crash (`next start` listens before it looks for its build). Healthy means: the port answers within `bind_wait`, then the unit stays `active` for `APP_STABLE_SECS` without systemd restarting it. Call it right after the start (an explicit start resets `NRestarts`, the baseline). `Err` carries a one-line reason. `verify_app_up` is `verify_unit_up` with `Readiness::Listening`.

`Readiness` (when an app counts as started): `Listening`, something accepts connections on the port (a Node app binds it itself); `HttpAnswer`, the port answers an HTTP request with at least one byte, because Docker's proxy accepts on a published port as soon as the container exists and drops the connection while the app inside is still starting.

`verify_unit_up` polls every 500 ms: an `NRestarts` above the baseline is `crashed while starting and systemd restarted it`; `ActiveState` `failed` or `inactive` is `exited while starting (state: ...)`; past `bind_wait` it is `did not bind port <port> within <n>s` or, for `HttpAnswer`, `did not answer HTTP on 127.0.0.1:<port> within <n>s (is the container port right?)`. Then each second for `APP_STABLE_SECS` a restart or a non-active state is `bound port <port> but crashed within 10s`.

### `http_answers`

Any reply at all (an error page or a redirect included) to a plain `GET / HTTP/1.0` with `Host: localhost` and `User-Agent: vps-panel-agent`, read within 3 s.

### `log_journal_tail`

`pub(crate)`. Appends the unit's last journal lines (`journalctl -u <unit> -n <lines> --no-pager --output=short-iso`) to the task log, or a hint to run `journalctl -u <unit>` when it cannot be read.

### `RUNTIME_ARTIFACT_DIRS`

What a running Node app needs from install and build: `node_modules`, `.next`, `.output`, `dist`, `build`, `out`. `npm ci` deletes `node_modules` up front and build tools (next build, vite, CRA, nuxt) empty their output directory before writing, so a failed install or build used to leave the live app with nothing to start from on its next restart.

### `BUILD_SNAPSHOT_BASE`

`/var/lib/vps-panel/build-snapshots`; an app's snapshot is `<base>/<name>`, mode `0o700`. Outside every source tree on purpose: a copy inside the project (say `node_modules.prev`) would be crawled by tsc, eslint and tailwind during the very build it protects.

### `SNAPSHOT_COMPLETE`

`.complete`, written into a snapshot once every artifact is saved. Its content is the source dir the snapshot was taken from (see `snapshot_source_dir`).

### `ArtifactSnapshot`

The app's runtime artifacts as they were before an install or build (`source_dir`, snapshot `dir`, saved `names`), and the `commit` the checkout was on (`hold_commit`, kept in the snapshot's `.commit`), so a failure can put them back.

- `take` / `take_in`: build output (`.next`, `.output`, `dist`, `build`, `out`) is saved as a real copy, because compilers such as tsc rewrite their files in place and a hard link would change with them. `node_modules` is saved as hard links (`cp -al`), fast and free on disk, and made separate when the next step may write into it (`separate_modules`). Without room for a copy the directory is saved as links and the log says what that means. A directory that cannot be saved at all is logged and left unprotected (`could not save ... a failed build cannot restore it`), and a partial copy of it is removed, since it must never be taken for a saved build. If the snapshot directory cannot be created the log says a failed build cannot be undone. Before saving, `recover_interrupted` runs: a snapshot still present was neither discarded nor restored, meaning the agent was restarted in the middle of that install or build (a panel update does this). What that run left in the source tree is half written and the snapshot is the last build that worked. Only a snapshot that got as far as writing `SNAPSHOT_COMPLETE` is put back; the marker also names the tree it was taken from, for the agent start that finds it (`recover_interrupted_builds`).
- `recover_interrupted`: puts back a complete snapshot an interrupted run left in `dir`. One the agent was stopped in the middle of saving (no marker) is not used: the live build it was copying is still whole.
- `restore`: removes the live directories, puts the checkout back on the remembered commit (`app_git::roll_back`), moves the saved directories into place, removes the snapshot directory, and returns `Restored` (`restoring the previous build was incomplete, see above` in the log otherwise). It works in the folder the snapshot was taken from (`PinnedDir`): when another folder is at that path now, nothing is put back. When the checkout could not go back, the commit that runs is written down (`remember_running_commit`, `<base>/.running/<app>`), so the update stays offered.
- `separate_modules`: replaces the hard links of the saved `node_modules` with a real copy. Called whenever what follows may write into the existing packages (`npm install`, a build or command on its own, no lockfile); `npm ci` deletes `node_modules` first, so the links are safe there.
- `mark_restarted`: writes `.restarted` just before the app is restarted on the new build. From then on an agent restart must not take the new version away (`left_by_interrupted_run`, `recover_interrupted`), whatever the checkout says.
- `discard`: removes the snapshot directory.
- `left_by_interrupted_run`: the complete snapshot an interrupted run left in `dir`, when the build it saved is no longer whole in `source_dir` (`artifact_is_broken` for any saved directory), or the checkout has moved off the remembered commit and the restart was not reached. `None` when there is no such snapshot, or everything it saved looks finished in the live tree: the agent was stopped after the build was done, or the operator has built by hand since, and the newer build stays.

### `Restored`

What `restore` managed: `build`, and `checkout` (`app_git::Rollback`). `complete()` is both.

### `artifact_parts`, `fits_on_disk`, `copy_artifact`, `link_artifact`

How one directory is saved. `.next` is copied without its `cache`, which can be gigabytes and is rebuilt. A copy needs its size (`du`) plus `DISK_HEADROOM` (512 MiB) free; `cp -a --reflink=auto` shares the blocks where the filesystem can.

### `is_real_dir`

A directory by `symlink_metadata` (a symlink to a directory does not count).

### `ARTIFACT_DONE_FILES`

The file a finished install or build writes last into an artifact directory: npm its hidden lockfile (`node_modules/.package-lock.json`), `next build` the two files `next start` refuses to run without (`.next/BUILD_ID`, `.next/prerender-manifest.json`), Nitro (Nuxt) its build description (`.output/nitro.json`).

### `artifact_is_broken`

Whether the live copy of a saved artifact directory is what an install or build stopped half-way leaves behind: gone (`npm ci` and the build tools delete it first), empty (not `populated` by `classify_dir`), or without a file from `ARTIFACT_DONE_FILES` that the saved copy has.

### `RECOVER_TASK_PREFIX`, `recover_interrupted_builds`

`apps.recover:`. At agent start `recover_interrupted_builds` puts back the build of every app whose install or build the previous agent was stopped in the middle of (a restart by hand, a crash, the server going down). Before it existed, the half-written `node_modules` or build output stayed in place and the last working build stayed in its snapshot until the next Install, Build or Update put it back (`recover_interrupted`); until then the app could not start. It is spawned, so a slow disk does not hold up the socket. Each app it restores gets an `apps.recover:<name>` task saying what was done.

It skips names that fail `validate_name`, Docker apps, snapshots whose marker names no tree (`snapshot_source_dir`), snapshots `left_by_interrupted_run` does not return, and apps with a running task: a deploy or update started since the agent came up has put the snapshot back itself and is using the directory. After a complete restore it calls `restart_on_restored_build`.

### `snapshot_source_dir`

The tree the snapshot in `dir` was taken from, as its marker names it (and passing `validate_source_dir`). `None` for a snapshot from before the marker said so: nothing ties it to the app that has its name today (delete did not remove snapshots then), so it waits for that app's next Install, Build or Update as it always did.

### `restart_on_restored_build`

The app's process ran while files were deleted and replaced under it, or gave up starting without them. It is restarted on the build that is back if it is an app that is meant to run: enabled (`UnitFileState` `enabled`), not stopped (`ActiveState` `active`, `activating` or `failed`), and on a routing slot (`ensure_has_slot`). The task log says `restarted <unit> on the restored build` or `could not restart <unit>: <e>`.

### `classify_dir`

Classifies a directory as `"missing"` (absent, not a directory, or unreadable), `"empty"` or `"populated"`. Cheap: one stat and, if it exists, at most one `ReadDir` poll.

### `SourceStateResp`, `source_state`

`state` is `"missing"`, `"empty"` or `"populated"`, as classified by `classify_dir`. `source_state` is a lightweight "is there code at `/srv/apps/<name>/` yet?" probe used by the `/apps/new` form to gate the Deploy button. It returns the classification without requiring the app to be registered in `panel.db`; Deploy would otherwise blindly write a systemd unit pointing at an empty folder and fail to start. It validates `name` so it cannot be abused as a generic filesystem probe.

### `DeleteQuery`, `delete`

`wipe`: when true, also `rm -rf` the source directory after stopping the unit. Guarded server-side: only folders of their own under `/srv/apps/` are wiped (`is_wipeable_app_dir`). For a Docker app it also means its data volumes.

`delete`, in order:

1. Refused (`Conflict`, naming the task on the Tasks page) while one of the app's tasks runs (`running_app_task`). A deploy or update still running used to go on after the delete and write the unit and the vhost again, for an app the panel no longer lists. Its npm steps end by themselves now (`NPM_STEP_LIMIT`), so the operator can wait for it to finish (the refusal says "wait for it to finish, then delete the app") and delete then.
2. The Docker config is read before anything is removed: it names the container, image tags and volumes to clean up.
3. `lookup_app` also before the unit file goes: with no `panel.db` row, the unit is where the app's folder comes from, and its vhost used to be left behind.
4. Stop, disable, remove the unit file and `/etc/vps-panel/apps/<name>.env`.
5. Only the app's own `# vps-app:<name>` vhost is removed (`remove_app_vhost`): a file of that name the app did not write (a hand-made vhost) used to be deleted too.
6. `daemon-reload`, then `reset-failed`: systemd keeps a failed unit in memory after its file is gone, and an app deleted while it was crash-looping stayed in the Apps list as a row that opened a 404.
7. Docker: `docker_apps::remove_app(name, spec, wipe)`. One from a registry has no checkout and is done here; one built from Git goes on like a Node app (mirror, folder).
8. The mirror (`app_git::remove_mirror`), its login file, the saved copies of the env file (`env-backups/<name>.env.*`) and the build snapshot are removed: the fetch cache is no use without the app, and neither is the build an interrupted install saved, which would otherwise be put back into a later app of the same name.
9. Optional wipe of the source dir (or `/srv/apps/<name>`). Hard-checked with `is_wipeable_app_dir`, so a corrupt `panel.db` cannot make the agent `rm -rf` an arbitrary path. The rest of the delete already succeeded by then, so a folder that could not be removed, or is not under `/srv/apps`, comes back as the sentence `folder_kept` and the panel shows it.

### `is_wipeable_app_dir`

A folder of its own under `/srv/apps` (one or more non-empty segments, none `.` or `..`, trailing slashes allowed). The prefix check alone used to also pass `/srv/apps/` itself (every app) and `/srv/apps/../etc`. Test `only_a_folder_of_its_own_under_srv_apps_is_wiped` also refuses `/srv/apps`, `/srv/apps/shop/../..`, `/srv/appsx/shop`, `/etc`, the empty string and `/srv/apps//`.

### `start`, `stop`, `restart`

- `start`: Start = enable + start (`enable --now`), so the app comes back after a reboot until the operator stops it. Requires a slot (`ensure_has_slot`).
- `stop`: Stop = stop + disable (`disable --now`). A plain `systemctl stop` left the unit enabled, so a "stopped" app started again on the next reboot (and a broken one crash-looped from then on).
- `restart`: also enables, so restarting a stopped app keeps it running after a reboot, the same as Start. Requires a slot.

### `update`

One-click "pull + reinstall + restart" for a panel-managed app. It needs only the name (the source dir comes from `panel.db`), then runs `git pull --ff-only`, `npm ci` (or `npm install`), `npm run build` (if defined) and `systemctl restart vps-app-<name>.service`, and returns a task id so the panel can stream the log and redirect on completion. It does not write the systemd unit, env file or nginx vhost (those are unchanged by an update).

While Update all works through its queue, this update waits its turn in it (`app_update_queue::join`): two builds at once is what the queue is there to prevent. The caller then gets and follows the queue's task id, which names this app's own log. Otherwise `prepare_update`, task `apps.update:<name>`, `UpdateJob::run`.

### `UpdateJob`, `prepare_update`

`UpdateJob` is an app update that passed its checks, ready to run as a task: the single Update button and the Update all queue both run it. `slot_port`: `None` means the app has no routing slot (port 0), so it is built, not restarted. `repo_url` is `stored_repo_url`. `node`: a Node app's checkout and unit; `None` for a Docker app.

`prepare_update` requires the app (`NotFound`); a Docker app only needs no running task; a Node app's command before restart (`stored_before_restart`: `apps.pre_restart_command`; no such column or an empty value means off) must be one `BeforeRestart::new` accepts; a Node app needs a recorded source dir (`app has no recorded source_dir`) that is a git checkout (`... is not a git checkout - nothing to pull`), a saved URL that passes `check_repo_url`, and no running task.

`UpdateJob::run` runs the update as `task` and finishes it, returning true when it worked: `docker_apps::run_update` or `run_app_update` (both boxed), then `done` or `error: <e>` in the log. `app_update_queue::run_one` reads that `error: ` line back as the failure reason.

### `refuse_if_app_task_running`, `running_app_task`

One deploy stage or update per app at a time: two runs in the same checkout corrupt `node_modules` / `.next`, and they would share the app's build snapshot (`Conflict`: `a <what> of <name> is already running - wait for it to finish`). `running_app_task` returns the app's still-running task as `(what, task id)`: `deploy` (`apps.create:<name>`), `update` (`apps.update:<name>`), `command run` (`apps.command:<name>`, `app_command.rs`) or `build recovery` (`apps.recover:<name>`, `recover_interrupted_builds`).

### `run_app_update`

`slot_port` is `None` for an app with no routing slot: it is built but not restarted (see `set_routing`).

1. Save the build and the commit (`ArtifactSnapshot::take`, `hold_commit`), then fetch into the app's mirror as root and `pull --ff-only` in the checkout as its owner (`pull_checkout`, `app_git.rs`). A failed pull moved nothing and discards the snapshot.
2. Install and build (`install_and_build`, `build_env_for`). Without a lockfile the saved packages are separated first.
3. The command before restart, when the admin set one (`BeforeRestart::run`). The previous version still runs and serves meanwhile. It also runs for an app without a slot, so the next start finds its database ready.
4. `AfterUpdate::port_to_start` decides whether the app is started: one with no slot stays down (`app has no domain assigned - skipping restart`), and a stopped one stays stopped, except after its own Update button. Then `mark_restarted`, restart the unit, and `verify_app_up` with 45s (45 seconds) to bind. Up: discard the snapshot.

A failure in 2 to 4 restores the build, the packages and the checkout. After a failed install or build the app, if it has a slot and was active, is restarted on the restored artifacts, because the build tools replaced files under the running process. After a failed command it is NOT restarted: the running process is left alone. After a failed restart or start check it is restarted and verified again, unless it was stopped before the update, or by someone meanwhile: then it is stopped again. The error says what failed and ends with `Rollback::sentence()`: normally that the checkout is back on the previous commit too, so the update is still offered. What the command changed in a database is not undone, which is why a migration has to work with the previous version as well.

### `pull_checkout`

`pub(crate)`. Update's pull: fetch into the app's mirror as root, then `pull --ff-only` in the existing checkout as its owner (after `normalize_checkout_owner`). `repo_url` `None` means the URL the mirror was made from, else the checkout's own origin (`legacy_fetch_url`). A given URL is checked with `check_repo_url` here: the URL saved on the app page is not checked when it is saved, and a Docker app's update used to arrive here with it unchecked, while root fetches it. With no usable URL at all it pulls from the checkout's own origin as its owner. Ends with `chown -R apps:apps` when `apps_uid != 0`.

### `install_and_build`

`install_packages`, then `run_build` with `build_env`; both chown to `apps:apps` before and after when the `apps` user exists, and the deploy uses the same two. `npm ci` runs when the repository has a `package-lock.json` (`has_lockfile`), else `npm install`. A lockfile only an earlier install made is not in git and stops the next pull: it is removed before a pull (`drop_own_lockfile`), and `npm install` runs with `--no-package-lock` for such a repository.

### `PatchEnvResp`, `patch_env`

`restarted` is false when the app has no routing slot (it stays down, see `set_routing`) or no unit yet: the values are saved for its next start.

`patch_env` upserts entries into the app's EnvironmentFile and restarts it. Keys not in the request keep their values. History: it used to rewrite the whole file from the request, so patching one key (MCP `apps.patch_env`) deleted `DATABASE_URL` and every other variable. Variables a build reads still need an Update. At least one entry is required, keys go through `validate_env_keys`, the file is parsed and rendered in the app's format (`parse_app_env` / `render_app_env`, Docker or systemd), written `0640` and chowned `root:apps`. It restarts only when the unit file exists and the app has a slot: an app with no slot must not be started on its stale port.

### `EnvResp`, `get_env`

`env` is the EnvironmentFile's `KEY=VALUE` pairs in file order: a Docker app's values as stored (newlines escaped as `\n`), a Node app's as the app gets them; empty when the file does not exist.

`get_env` reads `/etc/vps-panel/apps/<name>.env`; a file that exists and cannot be read is an error, here and in `patch_env`, never an empty list. It holds secrets: the panel reads it for admins only and no MCP tool calls it.

### `list_env_files`

Lists every `.env*` file inside an app's source directory. These are the files the app's own framework reads (e.g. Next.js `.env.local`), distinct from the systemd EnvironmentFile at `/etc/vps-panel/apps/<name>.env`. Folders are opened as `PinnedDir` and files read with `read_plain_file`, so a link the app's user made is not followed. Works for panel-managed and external apps alike: the source dir comes from `resolve_source_dir` (`panel.db`, then the unit file, then `/srv/apps/<name>`). The walk is a DFS over an explicit stack so a deep tree cannot blow the call stack, applies the scan limits above, reads files up to `ENV_FILE_MAX_INLINE` lossily, and sorts the result by relative path.

### `save_env_file`

Creates or overwrites a `.env*` file inside an app's source directory, then optionally restarts the app so the new values take effect. The path is locked to a relative `.env*` path inside the source dir (`validate_env_rel_path`), so this cannot be abused to write arbitrary files on the box; bodies above `ENV_FILE_MAX_WRITE` are refused. An existing file keeps its mode; a new one gets `0640`. The file is chowned to the source dir's owner so the app's own user (`apps` for panel apps, root for external ones) can read the file just created.

### `delete_env_file`

Deletes a `.env*` file from the app's source dir, then optionally restarts. `path` is validated the same way as save (relative, `.env*`, cannot escape the folder). `NotFound` if the file is not there; `target is not a regular file` for anything else.

### `set_entrypoint`

Rewrites the `ExecStart=` line of a panel-managed app's systemd unit, then `daemon-reload` and restart so the new entrypoint takes effect. Only the `ExecStart` line is touched; every other directive (WorkingDirectory, User, EnvironmentFile, sandboxing) is preserved verbatim. Refused for a Docker app (it runs its image's own command; change the image instead). The value gets the same guard the deploy path uses (`validate::clean_exec_start`): one plain command on one line that starts with its program. A unit with no `ExecStart` line is `Invalid`; no unit file is `NotFound`. An app with no slot must not be started on its stale port (see `ensure_has_slot`): the new command is then saved for its next start and `restarted` is false.

### `SetRouting`, `SetRoutingResp`, `ROUTING_BIND_WAIT_SECS`

`SetRouting.subdomain`: the FQDN of the port-mode site to bind to, or null to take the app off its slot; must be given together with `port`. `SetRouting.port`: the site's `upstream_port`, what the app must listen on.

`SetRouting.port_change`: the app keeps its domain and only the port changes (default false).

`SetRoutingResp.state`: `"assigned"`, `"unassigned"`, and with `port_change` also `"stopped"` (the app was not running: new port written, not started) or `"kept"` (it did not come up on the new port and is back on the old one; `bound` says whether it answers there). `bound`: assign only, the app came up on the new port within the wait window. `log`: the journalctl tail (40 lines, after the reason) when `bound` is false, so the panel can show why.

`ROUTING_BIND_WAIT_SECS` is `45`, the same window `run_deploy` gives a fresh app: it covers compile-on-start and first-run migrations.

### `set_routing`

Moves a panel-managed app onto another routing slot (a port-mode site from `/domains`) or takes it off its slot. The site owns the vhost and the cert, so the app side of a move is only: rewrite PORT, drop a self-owned app vhost if the app still has one, restart. Unassign stops AND disables the unit: an app with no slot must not come back on reboot and quietly serve whatever site still proxies to its old port.

- Panel-managed apps only (the `vps-app-<name>.service` file must exist, else `NotFound`): external units use a different name, run as root and carry no `PORT=` line that could safely be rewritten.
- Refused while a deploy or update of the app runs.
- Target: both null unassigns; both given must be a safe subdomain (lowercased, trimmed) that nothing else serves (`refuse_taken_name`) and a port `check_port` accepts (1024 to 65535, not 10000); mixing is `Invalid`. Only port-mode sites are valid targets (`/etc/nginx/sites-available/site-<sub>` must exist, else `no port-mode site for <sub> - create it on /domains first`): the site vhost is what routes the name, so there is never a second vhost to write here.
- The unit is stopped before anything else: that releases the old port (so the in-use check cannot trip over the app itself) and guarantees nothing serves a half-rewritten config.
- A new port that is in use is a `Conflict`; after waiting up to 2 s for it to come free; before reporting it the app is put back the way it was found (started again if it ran).
- A vhost the deploy wrote itself (the app was deployed before a site existed for the name) leaves together with the app when it moves to another name or is unassigned, exactly like `delete` (`remove_app_vhost`). `site-*` files are never touched: they are the free slot afterwards.
- Unassign: `systemctl disable` and return `unassigned`.
- Assign with a changed port: a Docker app's port is the host side of its `-p` publish, so its unit is rendered again (`docker_apps::write_unit`); the container keeps listening on its own port and `PORT` in its env file is the container's business. A Node app gets `write_unit_port` and `rewrite_env_file_port`. Then `daemon-reload`, and `enable --now`.
- Verification: `docker_apps::verify_up` or `verify_app_up` with `ROUTING_BIND_WAIT_SECS`. If the app does not come up, the binding itself is what the operator asked for and stays; only the app is misbehaving (typically a start script with its own hard-coded `-p`). The journal goes back in `log` and the crash loop is ended: stopped AND disabled, so it does not return on reboot either.

- With `port_change`: an app that was not running stays stopped. An app that answered on its old port and does not come up on the new one gets its unit and env file back as they were and is started again (`go_back_to_port`). One that did not answer on the old port either stays on the new port, stopped and disabled, as in an ordinary assign: the old port may be what was wrong.

### `ensure_has_slot`

A panel row with `port = 0` means the app was taken off its routing slot on purpose (`set_routing`). Starting it would bind the stale port and serve whatever site still points there, so every start path checks this (`Conflict`: `<name> has no domain assigned - pick one on /apps/<name> first`).

### `remove_app_vhost`

Removes `/etc/nginx/sites-available/<subdomain>` and its `sites-enabled` symlink only when its first line is this app's own marker `# vps-app:<name>`, also removes the domain's redirect files (`redirects::remove_domain_files`), then reloads nginx if `nginx -t` passes.

### `write_unit_port`

Replaces the unit's `Environment=PORT=` line, or inserts one after `EnvironmentFile=` (or at the end) if a hand-edited unit lost it. Written `0o644`.

### `rewrite_env_file_port`

systemd lets `EnvironmentFile=` override `Environment=`, so a `PORT=` line in `/etc/vps-panel/apps/<name>.env` would silently win over the unit. It is rewritten when present; when absent the unit's value already rules. The atomic write leaves the file `root:root`, and the unit's user must read it, so it is chowned back to `root:apps` (when the `apps` user exists).

### `resolve_source_dir`

An app's source directory: the `panel.db` / unit-file lookup first (when that directory exists), then the `/srv/apps/<name>` convention. `NotFound` if neither exists on disk.

### `validate_env_rel_path`

Validates a relative `.env*` path supplied by the operator: 1 to 256 characters after trimming, relative (no leading `/`), no backslashes, at most 4 segments, no empty, `.` or `..` segment, only ASCII alphanumerics and `.` `_` `-` in each segment, and a file name (last segment) starting with `.env`.

### `restart_unit_for`

Restarts the systemd unit backing an app. Prefers the panel-managed `vps-app-<name>.service` when its unit file exists, restarted through `app_systemctl`; if that app has no slot (`ensure_has_slot` fails) nothing is restarted and there is no fallback, since an app with no slot must not be started on its stale port. Without a panel unit file it falls back to the external `<name>.service` convention, where `external_service_status` returns empty strings when that unit does not exist (`LoadState=not-found`), which counts as no unit. Returns the unit it restarted, or `None` when no unit exists (e.g. the operator is editing env files before the first deploy), the app has no slot, or the restart failed.

### `existing_file_mode`, `dir_owner`

The permission bits (`& 0o777`) of an existing file, and the `(uid, gid)` of a directory; `None` off unix.

### `is_valid_env_key`, `validate_env_keys`

A key must match `[A-Za-z_][A-Za-z0-9_]*`.

### `render_app_env`, `parse_app_env`

An app's env file has two readers. `docker run --env-file` takes every line literally. systemd (a Node app's EnvironmentFile) drops backslashes, strips a leading quote and joins lines after a trailing backslash: written the literal way, a JSON value lost the `\` of its `\n`s, a newline became the letter `n`, and a value starting with `'` swallowed the variables after it. So a Node app's file is written quoted for systemd (`render_unit_env_file`) and read back the way systemd reads it (`parse_unit_env_file`), and the app gets exactly the value it was given. A Docker app's file uses `render_env_file` / `parse_env_file`.

### `unit_env_to_docker`

An env file written for systemd, rewritten as the file `docker run --env-file` reads the same values from. Which of the two formats an app needs is only known from its first deploy on: variables saved before it (`patch_env`) are written for systemd, and a first Docker deploy that kept that file used to give the container every quoted value with its quotes and backslashes (`write_deploy_env` calls this).

### `systemd_env_quote`

One value as systemd's EnvironmentFile parser takes it: as is when nothing in it is special there (no backslash or newline, not starting with `'`, `"`, space or tab, not ending with space or tab), else in double quotes, where only `"`, `\`, `$` and a backtick need a backslash and a newline is kept.

### `render_unit_env_file`

`KEY=<systemd_env_quote(value)>` per line, with every `\r` removed from values first.

### `parse_unit_env_file`

`pub(crate)`. The variables systemd gets from an EnvironmentFile, in file order, following its parser's rules (`systemd.exec(5)`, `env-file.c`), so a file written before `render_unit_env_file` existed reads as what its app has been running with. It is a state machine (`PreKey`, `Key`, `PreValue`, `Value`, `ValueEscape`, `Single`, `Double`, `DoubleEscape`, `Comment`, `CommentEscape`): `#` and `;` start comments (a backslash continues a comment line); a key ends at `=` and has trailing blanks trimmed, and a line without `=` is dropped; an unquoted value has its leading blanks skipped and its trailing whitespace dropped (the `trailing` index marks where that whitespace starts); a backslash outside quotes keeps the next character and joins lines; single quotes are literal; inside double quotes only `"`, `\`, backtick and `$` are unescaped, any other escaped character keeps its backslash, and backslash-newline is a continuation; quoted and unquoted parts concatenate; invalid key names are dropped; a value still open at end of file is kept.

### `parse_env_file`

`pub(crate)`. `KEY=VALUE` pairs of a Docker app's env file written by `render_env_file`, in file order. Values come back as stored (newlines stay escaped), so rendering them again is lossless. Comments, blank and malformed lines (and invalid keys) are skipped.

### `build_env_for`

The app's EnvironmentFile as `(key, value)` pairs for a build (parsed with the systemd rules), so variables read at build time (`NEXT_PUBLIC_*`, anything `next.config` reads) reach it with the values the running app gets. Empty when the file does not exist yet.

### `existing_exec_start`, `start_command_of`

The `ExecStart` of an existing unit file, for a re-deploy that did not send one. `start_command_of` reads it from a unit's text; a server transfer uses it too.

### `render_env_file`

Docker format: `KEY=value` with newlines written as `\n` and `\r` removed.

### `port_held_by_other`

`pub(crate)`. The port answers, and not because this app's own unit holds it (a re-deploy of a running app is not a conflict). Its unit counts only when it is `active` and runs on that very port (`unit_port`): a running app redeployed onto a port another program holds used to pass, and the restart onto it took the app down.

### `unit_port`

The port an app's unit runs it on: `Environment=PORT=` (a Node app) or the `-p 127.0.0.1:<port>:` publish (a Docker app). Test `the_port_a_unit_runs_on`.

### `port_in_use`, `dns_resolves_locally`

`port_in_use`: binding `127.0.0.1:<port>` fails. `dns_resolves_locally`: the name resolves to at least one address (used only as a warning by `run_deploy`).

### `stored_repo_url`

`pub(crate)`. The Repository URL saved on the app page (`apps.repo_url`), trimmed, `None` when empty.

### `normalize_checkout_owner`

For a checkout under `/srv/apps/` when the `apps` user exists: if the top directory is not owned by `apps`, or anything in its `.git` is not (`app_git::owned_by`), the whole tree is handed to `apps` (`give_to_apps`: `chown -hR` inside the opened folder). This keeps `app_git::owner_of` (which reads `.git`'s owner) pointing at `apps` and keeps git as `apps` able to write every file in `.git`.

### `fetch_url`, `legacy_fetch_url`

`fetch_url`: where the app's code comes from: the Repository URL saved on the app page, else what an older checkout recorded (`legacy_fetch_url`). `legacy_fetch_url` is for apps with no Repository URL saved: the URL the mirror was made from (`app_git::mirror_url`), or the checkout's own origin if it is still a remote URL. Either way it must pass `is_safe_git_url` (and not be a misused alias), since root fetches it.

### `lookup_app`

`pub(crate)`. `(subdomain, port, source_dir)` from the `apps` row. Fallback when the `panel.db` row is missing (manual cleanup, panel out of sync): scan the disk, taking `Environment=PORT=` and `WorkingDirectory=` from the unit file and the subdomain from the vhost carrying the app's marker (`scan_marker`). `None` when there is neither a row nor a unit file.

### `scan_marker`, `field`

`scan_marker` returns the file name in `sites-available` whose body contains `# vps-app:<name>\n`. `field` reads `KEY=value` out of `systemctl show` output.

### Tests

- `the_port_a_unit_runs_on`: `Environment=PORT=3005`, a Docker `-p 127.0.0.1:7010:3001` publish, and `None` for a unit without either.
- `a_unit_env_file_gives_the_app_the_value_it_was_given`: plain, empty, JSON with `\n`, leading quote, leading apostrophe, inner apostrophe, Windows backslashes, trailing backslash, `$HOME` / backtick / quotes, padding spaces, multi-line PEM all round-trip through `render_unit_env_file` / `parse_unit_env_file`. A value with nothing special in it is written as before (`PLAIN=...`, `INNER=it's fine`). CRLF pasted from a browser becomes a plain newline.
- `an_older_env_file_reads_the_way_systemd_reads_it`: what `render_env_file` used to write for a Node app, and what systemd made of each line (`A="x y"` is `x y`, `C=a\nb` is `anb`, `D=  padded ` is `padded`, `E='single' ` is `single`, `BAD KEY=1` dropped, `F=\"q` is `"q`). A value starting with a quote ran on into the next lines (`A='oops\nB=2\n` is one variable). A Docker app's file is still every line as it is.
- `tracker()`: a `TaskTracker` on a throwaway `panel.db` with the `tasks` table.
- `a_build_cut_short_by_an_agent_restart_gets_its_saved_artifacts_back`: an update saves the build, `npm ci` empties `node_modules`, and the agent is restarted, so nothing discards or restores the snapshot. The next run puts the saved build back before it saves again, and a build that fails after it still has that build to go back to. A snapshot the agent was stopped in the middle of saving (no marker) is partial while the live build is whole: it is not put back.
- `built_app()`: a tree with an installed and built app in it (`node_modules/.package-lock.json`, `.next/BUILD_ID`, `.next/prerender-manifest.json`, a module and a page).
- `an_agent_start_puts_back_the_build_an_interrupted_run_left_saved`: no leftover snapshot, nothing to do. Stopped while `npm ci` had unpacked half of the new `node_modules`: both saved directories go back. Stopped during `next build` (output emptied, no `BUILD_ID` yet, the install before it had finished): the module file was replaced, not rewritten, since the snapshot is hard links to the old files; both directories go back, because the old build output belongs to the old `node_modules`. Stopped after the build had finished (the new version was being started): the new build is whole and stays, and the snapshot waits for the next build. A snapshot from before the marker named its tree (empty marker) is left to the next Install, Build or Update, and so is one still being saved (no marker).
- `a_saved_build_does_not_change_when_files_are_rewritten_in_place`: `.next`, `dist` and (after `separate_modules`) a package file are overwritten in place, and the restore still brings the old content; `.next/cache` is not saved.
- `an_interrupted_update_puts_the_checkout_back_with_its_build`: the checkout moved and the build is whole, but the restart was not reached: build and commit both go back, `.env` stays. Once `.restarted` is there, neither the agent start nor the next run takes the new version away.
- `the_command_before_restart_is_off_until_it_is_set`: no column, no value and no row are all off; a database that cannot be read is an error, not off.
- `an_env_file_saved_before_a_first_docker_deploy_is_rewritten_for_docker`: what `patch_env` writes while the app is not known to be a Docker app is systemd-quoted; docker reads every line as it is, so the quoting would reach the container. `unit_env_to_docker` gives the exact Docker rendering; a file with nothing systemd-specific is the same in both; a real newline is stored escaped, as a Docker app's values are.
- `npm_steps_are_named_without_their_options`, `app_units_are_recognised_by_name`, `only_a_folder_of_its_own_under_srv_apps_is_wiped`, `source_dirs_that_would_reach_the_unit_file`, `repository_urls_root_may_fetch`: see `npm_step_name`, `app_name_of_unit`, `is_wipeable_app_dir`, `validate_source_dir` and `check_repo_url` above.

## `agent/src/handlers/apps/folder.rs`

- `protect_apps_root`: makes `/srv/apps` `root:apps` without write rights for the group, at agent start, before each deploy, before each update and before a command in an app's folder (`apps.run_command`). The apps in it keep running and keep their own folders. The home of `apps` moves to `APPS_HOME` (`/var/lib/vps-panel-apps`) first: `make_home` copies `.gitconfig`, links the other dot folders of `/srv/apps` (`.npm`, `.cache`, `.config`) and is renamed into place, so an interrupted run starts again. Those three folders are made for `apps` in `/srv/apps` on every call when they are missing (`make_home_folders`), because the links in the home point at them and `apps` cannot make them there itself. `home_for` gives the new home wherever the user entry still says `/srv/apps`. `install.sh` sets the owner of the folder but does not make the home: `make_home` only runs while there is none.
- `PinnedDir`: an app's folder held open (`fs_atomic::Dir`) for as long as a deploy or snapshot needs it. `still_in_place` says whether the path is still that folder, `give_to` is `chown -hR` inside it.
- `put_in_place` renames a saved folder back, or copies it when it is on another disk. `remove_folder` removes a folder by name in its opened parent, so a link there is removed and not followed. `read_plain_file` reads a regular file up to a size, no links.
- `owner_of_new_app_folder`: what the file manager puts directly into `/srv/apps` goes to `apps`, as before the folder was root's.

## `agent/src/handlers/apps/names.rs`

`refuse_taken_name`: a name an app may be published under. Refused: the panel's own hostname (the configured and the live one), a name whose nginx file was not written by this app, a name another enabled vhost serves (`sites::vhost_serves_name`), `vps-panel.conf` and names starting with `site-`. A site on /domains for the name is what the app is meant to use, so that passes. Asked by `create`, again in the deploy task, and by `set_routing`.

## `agent/src/handlers/apps/previous.rs`

`PreviousVersion`: what an app was before a deploy touched it: the unit, the env file (and for a Docker app its spec) with mode and group, the port, and whether it ran and was enabled. `docker_apps::run_deploy` uses it too.

- `wrote_env`: the env file goes back only when this deploy wrote it and it still holds exactly those bytes. A variable a person saved while the deploy ran stays.
- `NEW_SETTINGS_KEPT`: the sentence that says a failed redeploy left the new settings in place. It is in the last line of the task, and `src/lib/appRows.ts` reads it to know which settings the panel's own row has to show; `the_panel_knows_the_sentence_that_says_the_new_settings_stay` pins that both files hold the same words.
- `undo_deploy`: when the app ran before, or the deploy would have moved it to another port, the files, the build and the commit go back and it is started and checked again. Otherwise `stop_new_version`: stopped and disabled, with the unit kept or removed.
- `put_back`: an app that was stopped stays stopped. When even its settings cannot be written back it is stopped and the message says to deploy it again.

## `agent/src/handlers/apps/after_update.rs`

`AfterUpdate`: whether an updated app is started. An app that was stopped is started by its own Update (`by_hand`) and stays stopped after Update all; one somebody stops while the update runs stays stopped. `stop_again` puts an app back to stopped after a failed start.
