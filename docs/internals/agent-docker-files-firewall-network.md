# Agent Docker apps, files, firewall and network

This is the per-file reference for the agent handlers `handlers/docker_apps.rs`, `handlers/files.rs`, `handlers/firewall.rs`, `handlers/hostname.rs`, `handlers/ipv6.rs` and `handlers/logs.rs`. It holds what the source comments of these files used to say, anchored to the symbol each fact belongs to (function, method, struct, field, const, test). `docs/INTERNALS.md` is the overview; read it first for how the panel, the agent and the host fit together.

## `agent/src/handlers/docker_apps.rs`

Docker image apps (runtime `"docker"`). One app is one container, run by the app's own systemd unit `vps-app-<name>.service`, so Start/Stop/Restart, the Apps list, the Logs page, the crash-loop limit and the "service failed" alert work exactly as they do for Node apps.

What a Docker app owns:

- `/etc/vps-panel/apps/<name>.docker.json`: its settings (`DockerSpec`), the source of truth. Its existence is what makes an app a Docker app (`is_docker_app`).
- `/etc/vps-panel/apps/<name>.env`: the container's environment (passed as `--env-file`).
- `vps-app-<name>.service`: rendered from those two plus the slot port (`render_unit`).
- Image tags `vps-app-<name>:current` (what the unit runs) and `vps-app-<name>:previous` (what Update rolls back to); container `vps-app-<name>`.
- When built from Git (`DockerSpec.build`): the checkout `/srv/apps/<name>` (the same mirror, deploy keys and apps-owned checkout as a Node app) and the tag `vps-app-<name>:build` (the last build, labelled with its commit).
- Named volumes `vps-app-<name>-<path>` (label `vps-panel.app=<name>`) for the folders kept across restarts and updates. Backups include them (`backups.rs` backs up `/var/lib/docker/volumes`).

Security model: the container publishes only on `127.0.0.1:<slot port>` and nginx routes the domain to it. Docker's port publishing bypasses ufw, so a `0.0.0.0` publish would be public whatever the firewall says: there is deliberately no option for it. There are no free-form docker flags either, so privileged mode, the host network, the Docker socket and host paths cannot be asked for.

### Constants

- `APPS_ETC_DIR` = `/etc/vps-panel/apps`.
- `DOCKER_CANDIDATES` = `/usr/bin/docker`, `/usr/local/bin/docker`. Both are on the agent's PATH, which is where its own `docker` calls (via `exec::run("docker", ...)`) find the binary; the unit needs the absolute path (`docker_bin`).
- `MAX_VOLUMES` = 10 folders to keep.
- `PIDS_LIMIT` = 4096. Threads count as processes, so this is generous enough for a JVM and still a ceiling for a fork bomb.
- `START_WAIT_SECS` = 90: first starts can run migrations or warm up a JVM.
- `REGISTRY_TIMEOUT_SECS` = 10: the timeout for asking the registry (`docker manifest inspect`, via `quick_install::remote_image_config_digests`) in `image_status`.
- `APPS_BASE_DIR` = `/srv/apps`.
- `BUILD_TIMEOUT_SECS` = 30 minutes (`pub(crate)`). A build that runs longer is stopped: the CLI is killed and the old image keeps running. A Node app's npm steps have the same limit (`apps.rs`).
- `MAX_BUILD_ARGS` = 50.
- `COMMIT_LABEL` = `vps-panel.commit`.
- Defaults: `default_memory_mb` = 1024, `default_cpus` = 1.0, `default_context` = `"."`, `default_dockerfile` = `"Dockerfile"`.

### `BuildSpec`

Build the image from the app's Git checkout instead of pulling one.

- `context` (default `"."`): the folder of the repo sent to the build, relative to the repo root.
- `dockerfile` (default `"Dockerfile"`): relative to `context`, as in Docker Compose.
- `args`: `--build-arg`s for the Dockerfile's `ARG` lines. They end up in the image's history, so they are not for secrets.

### `DockerSpec`

A Docker app's settings, saved as `<name>.docker.json`.

- `image`: e.g. `louislam/uptime-kuma:1`, `ghcr.io/owner/app:1.4`. Empty when the image is built from Git (`build`). Serde default empty.
- `container_port`: the port the app listens on inside the container. May be 0 before deploy (see `require_port`).
- `volumes`: folders inside the container kept in named volumes.
- `memory_mb`: 0 = no limit. Default 1024.
- `cpus`: 0 = no limit. Default 1.0.
- `build`: set means the image is built from the Dockerfile in `/srv/apps/<name>` (a Git checkout).

Settings saved before builds existed (no `build` key) still deserialize, as a registry image (test `build_settings`).

### Paths and names

- `config_path`: `<APPS_ETC_DIR>/<name>.docker.json`. `is_docker_app`: that file exists. `read_config`: parse it, `None` on any error.
- `container_name` = `vps-app-<name>`; `current_tag` / `previous_tag` / `build_tag` = `vps-app-<name>:current|previous|build`; `unit_name` = `vps-app-<name>.service` (all from `apps::VPS_APP_PREFIX`).
- `source_dir`: the checkout a Git-built app's image comes from, `/srv/apps/<name>`.
- `volume_slug`: lowercases ASCII alphanumerics and collapses every other run into one `-`, trimmed (`/app/data` -> `app-data`). `volume_name` = `vps-app-<app>-<slug>`.

### `volume_owner`

Returns the app a volume was made for, from its `vps-panel.app` label (`""` when it has none, i.e. docker prints `<no value>`); `None` when there is no such volume. Needed because names can run together: app `blog`'s `/api/uploads` and app `blog-api`'s `/uploads` are both `vps-app-blog-api-uploads`, so the label, not the name, says whose data it is.

### `normalize_spec`

Trims the image; folders lose a trailing slash (except `/` itself), blank and repeated folders are dropped; build paths lose a leading `./` and trailing slash, an empty context or Dockerfile goes back to the default, blank build args are dropped and arg keys trimmed.

### `validate_spec`

Validates everything but the container port, which Pull and Build may not know yet (see `require_port`). Rules:

- An image or a build from Git, not both (`give an image or a build from Git, not both`); a build is checked by `validate_build`, an image by `validate_image`.
- `memory_mb` must be 0 or 64..=1048576 MB.
- `cpus` must be finite, 0 (none) or at least 0.1, and not more than the server's CPU count (`std::thread::available_parallelism`).
- At most `MAX_VOLUMES` folders; each passes `validate_volume_path`, and no two folders may map to the same volume slug (e.g. `/app/data` and `/app-data` clash).

### `require_port`

Deploying needs the port the app listens on inside the container: `container_port == 0` is refused with "enter the port the app listens on inside the container".

### `validate_build`

`context` (unless `"."`) and `dockerfile` go through `validate_repo_path`; at most `MAX_BUILD_ARGS` build variables; each key must be a valid env key (`apps::is_valid_env_key`, `[A-Za-z_][A-Za-z0-9_]*`); values may not contain a NUL byte.

### `validate_repo_path`

A path inside the repo: 1-200 characters, relative, plain characters only (letters, digits, `/ . _ -`), no empty, `.` or `..` segments, and it may not start with `/` or `-` (so it can never be read as a flag). This is a syntactic check; where the path really leads is checked again on disk before a build (`resolve_build_paths`).

### `validate_volume_path`

An absolute folder inside the container, not `/`, at most 200 characters, letters, digits and `/ . _ -` only, no empty, `.` or `..` segments, and its slug must contain at least one letter or digit (so `/__` is refused).

### `validate_image`

A Docker image reference: `[host[:port]/]path[:tag][@sha256:<hex>]`, the path made of Docker's lowercase components (`is_path_component`). At most 255 characters. Nothing that could start with `-` (the image is passed as an argument) or carry systemd's `%` / `$` specifiers (it ends up in a unit file). Details:

- A digest must be `sha256:` plus exactly 64 lowercase hex digits.
- A `:` after the last `/` starts the tag; a `:` before it is a registry port. A tag starts with an alphanumeric or `_`, is at most 128 characters of alphanumerics and `_ . -`.
- The first path part is a host when there is more than one part and it contains `.` or `:` or is `localhost`; host is alphanumerics, `.` and `-`, starting alphanumeric; port is 1-5 digits.
- A bare single-component name starting with `vps-app-` is refused: the app's own tags live under `vps-app-*`, and running one would run another app's image ("is the panel's own tag for an app - use the image it was deployed from").

### `is_path_component`

Lowercase letters and digits, separated by exactly one `.`, one or two `_`, or any number of `-`; must start and end alphanumeric.

### `format_cpus`

Two decimals with trailing zeros and dot trimmed: 1.0 -> `"1"`, 0.5 -> `"0.5"`, 1.25 -> `"1.25"`.

### `render_unit`

The systemd unit for a Docker app. Pure, so it is unit-tested. The `ExecStartPre` run line is `<docker> run --detach --name vps-app-<name> --pull=never --label vps-panel.app=<name> --env-file /etc/vps-panel/apps/<name>.env -p 127.0.0.1:<port>:<container_port> --add-host=host.docker.internal:host-gateway --security-opt no-new-privileges --pids-limit 4096`, then `--memory <n>m` and `--cpus <n>` only when non-zero, `--log-opt` with `quick_install::DOCKER_LOG_MAX_SIZE` and `DOCKER_LOG_MAX_FILE`, one `-v <volume>:<folder>` per folder, and the image `vps-app-<name>:current` as the last argument. Each piece goes on its own line joined with a continuation backslash.

What the rendered unit itself says (its `#` lines):

- Header: "Written by vps-panel-agent (docker_apps.rs) from /etc/vps-panel/apps/<name>.docker.json. Change the app in the panel: a deploy, update or domain change rewrites it."
- `[Unit]`: `Description=VPS Panel app: <name> (Docker)`, `After=network-online.target docker.service`, `Wants=network-online.target`, `Requires=docker.service`.
- `Environment=PORT=<port>` is the routing slot. The container keeps its own port; docker publishes it on 127.0.0.1 only and nginx routes the domain here.
- `ExecStartPre=-docker rm -f <container>`, then the run line.
- `ExecStart=docker logs --follow <container>`: the main process follows the container's output into the journal and ends with it. It is deliberately not `docker run` in the foreground: the unit would then take the exit code an app gives on SIGTERM (2, 143, ...) and every Stop would end "failed".
- `ExecStop=-docker stop -t 20 <container>`, `ExecStopPost=-docker rm -f <container>`.
- `Restart=always`, `RestartSec=2s`, `TimeoutStopSec=45`: a container that exits for any reason is started again; Stop is not. Crash loops end after 5 starts in 5 minutes; the `StartLimit*` settings come from `/etc/systemd/system/vps-app-.service.d/10-vps-panel-start-limit.conf`.
- `[Install] WantedBy=multi-user.target`.

### `docker_bin`

The docker binary the unit runs, as an absolute path: the first of `DOCKER_CANDIDATES` that is a file. Missing: "Docker is not installed - install it from the Docker card under Quick install first".

### `write_unit` / `write_config`

`write_unit` writes `/etc/systemd/system/<unit>` mode 0644 atomically. `write_config` writes pretty JSON plus newline to `<name>.docker.json` mode 0640, ensuring `/etc/vps-panel/apps` exists with mode 0750.

### `image_id`

The `sha256:...` id of a local image (a tag or a reference), or `None` (also when the output does not start with `sha256:`).

### `tag` / `pull`

`tag` logs and runs `docker tag`. `pull` streams `docker pull` into the task log; a non-zero exit says to check the image name and tag, and that private registries are not supported yet.

### `ImageInfo` and `parse_image_info`

The ports and folders an image declares, from `docker image inspect`.

- `exposed_ports`: TCP ports from `EXPOSE`, sorted (`/udp` entries are dropped; a key without a protocol counts as TCP).
- `volumes`: folders from `VOLUME`, sorted: data the image expects to keep.
- `user`: the user the image runs as (`""` = root).

`parse_image_info` accepts the inspect array (takes the first element) or a bare object; `null` `ExposedPorts` / `Volumes` give empty lists (test `image_info_from_inspect`).

### `pull_and_describe` / `short_id` / `verify_up`

`pull_and_describe` pulls then logs "image <short id>: listens on <ports or 'no declared port'>; keeps <folders or 'no declared folders'>". `short_id` is the first 12 hex digits without `sha256:`. `verify_up` calls `apps::verify_unit_up` with `START_WAIT_SECS` and `Readiness::HttpAnswer`.

### `run_deploy`

`POST /apps` for runtime `"docker"`. The spec comes from the request, or from the saved settings when the request has none ("has no saved Docker settings - give the image and port"). Steps by source:

- From a registry: `pull` (pull and describe), `deploy`, `all` (pull + deploy). `build` is refused ("an image from a registry is not built here: Pull, then Deploy").
- Built from Git: `pull` (the checkout, via `apps::pull_source`), `build` (`build_image`), `deploy` (from `:build`), `all` (all three).
- `install` is refused for any Docker app ("a Docker app has no install step"); any other step name is "unknown step".

Each stage future is boxed (`Box::pin`): together in one state machine they overflowed a 2 MiB thread stack in debug builds.

### `deploy`

Starts the app on `source_ref` (a registry image, or the app's `:build`). Order:

1. `require_port`; refuse (409) when the slot port is held by something other than this unit (`apps::port_held_by_other`).
2. A registry image not on the server yet is pulled. A Git-built app with no `:build` image yet fails with "there is no build of this app yet: Build first".
3. `apps::PreviousVersion` keeps the unit, env file and settings file, and the ids of `:current` and `:previous`.
4. `prepare_folders_and_env`: the settings file, then the env file (`apps::write_deploy_env`). The settings file is what makes this a Docker app, and with it what says the env file is in docker's form. Before the first deploy there is none: an env file already there was written for systemd (by `patch_env`, or by a Node deploy of the same name that never got its unit) and is rewritten (`first_deploy` flag). If writing the env fails on a first deploy, the settings file is removed again, so it is not left behind over an env file that is still systemd's.
5. Volumes: one per folder. A missing volume is created with label `vps-panel.app=<name>`. An existing one with this app's label, or with no label (made before volumes were labelled), is reused. One labelled for another app is a 409: the two names run together, so keep that folder under another path or give this app another name.
6. The image the app ran until now is kept as `:previous` (only when it differs from the new one); then the new image is tagged `:current`.
7. Write the unit, `daemon-reload`, `enable`, restart. If the restart fails, a `docker run` failing in `ExecStartPre` (a port already taken, a bad flag) only shows in the journal, so the last 40 journal lines are logged.
8. Wait up to `START_WAIT_SECS` for the app to answer on `127.0.0.1:<port>`, then 10 s to confirm it stays up. On failure: log the reason and the last 80 journal lines.
9. Publish the vhost (`apps::publish_vhost`) and, after that, drop stale vhosts of the app (`apps::drop_stale_app_vhosts`).

When step 4 to 9 fails, an app that ran before goes back to its image tags, settings, env file and unit and is started again; a first deploy is stopped and disabled, with its unit left installed for a fixed re-run. A Git-built app's checkout goes back too, when `:current` is still the old build.

### `resolve_build_paths`

The build folder and Dockerfile as real (canonicalized) paths, both required to be inside the checkout, the folder a directory and the Dockerfile a file. Checked on disk because the repo decides what they are: a symlinked Dockerfile pointing at `/etc/shadow` would otherwise be read by the docker CLI, which runs as root. A missing checkout says "does not exist yet: Pull first". Test `build_paths_stay_in_the_checkout` pins that a symlink out of the checkout, as the Dockerfile (`Evil` -> a file outside) or as the folder (`up` -> the parent), is refused, as are a missing file, a folder given as Dockerfile and a missing checkout.

### `image_label`

(`head_commit` and `short_commit` are in `app_git.rs`.) `image_label` returns one label of a local image, or `None` when empty or `<no value>`.

### `ensure_buildkit`

Uses BuildKit (`docker buildx`) when it is there or can be installed (`apt-get install -y docker-buildx` with `DEBIAN_FRONTEND=noninteractive`); otherwise falls back to Docker's legacy builder (run with `DOCKER_BUILDKIT=0`), which cannot run `RUN --mount` lines.

### `build_image`

`docker build`s the app's checkout into `vps-app-<name>:build`, labelled `vps-panel.app=<name>` and `vps-panel.commit=<commit>`. Base images are pulled again (`--pull`) so an update also picks up their security fixes. `--progress=plain` with BuildKit. Build args are passed as `--build-arg` but the logged command line only says "(+ build variables)". The running app is not touched. Stopped after `BUILD_TIMEOUT_SECS`. Returns the new image id and logs "built <id> from commit <short>".

### `run_update`

`POST /apps/:name/update` for a Docker app.

- From a registry: an image pinned to a digest (`@`) has nothing newer to pull and returns Ok. Otherwise pull again; a failed pull says "The app keeps running the current image." Then `swap_in`. With nothing newer, `start_if_down` still starts an app that is down when `AfterUpdate` says so, and reports when it does not start.
- Built from Git: pull the checkout (`apps::pull_checkout`); when HEAD equals the commit label of `:current`, log "already running commit" and only start the app if it is down (`start_if_down`). Otherwise build; a failed build says "The app keeps running the current build." Then `swap_in` from `:build`. When the build or `swap_in` fails, the checkout goes back to the commit it was on before the pull (`app_git::roll_back`), so the update stays offered.

Either way the app moves onto the new image only if it changed, and back to the previous one if it does not come up.

### `swap_in`

Moves the app onto `source_ref`'s image: `:current` becomes `:previous`, the new image becomes `:current`, restart and verify. When it is the image already running, only `start_if_down` runs. `AfterUpdate::port_to_start` decides about the restart: with no slot port, or for a stopped app in Update all, the tags move but nothing starts. On success the image that was `:previous` before (two updates back) is no longer a rollback target and is removed with `docker rmi`, unless it is the old current or the new image. On failure: log the reason and 60 journal lines; with no previous image there is nothing to roll back to; otherwise `:previous` is tagged back as `:current`, restarted and verified, and the error reports whether the previous image came back up. An app that was stopped before the update, or was stopped meanwhile, is not started.

### `remove_app`

Removes everything but the unit and env file (`apps::delete` removes those, and a Git-built app's mirror and checkout): the container, the app's three image tags, the settings file and, with `wipe`, the data volumes, including ones a later deploy no longer listed (found by the `vps-panel.app=<name>` label). `docker rmi` of a tag only untags; the image itself goes only when nothing else uses it. Only this app's data is removed: a volume whose name it shares with another app's (see `volume_owner`) or that carries no label is left.

### `VolumeInfo` / `DockerAppInfo` / `info`

`GET /apps/:name/docker`. `VolumeInfo.host_path` is where the data sits on the server (`docker volume inspect` Mountpoint), once the volume exists. `DockerAppInfo.previous_id` is the image Update rolls back to; `current_commit` / `previous_commit` are, for a Git-built app, the commits those two images were built from.

### `ImageStatus` / `image_status`

`GET /apps/:name/image-status`: does the registry have a newer image than the one the app runs? The same digest comparison as n8n's update badge (`quick_install::remote_image_config_digests`, bounded by `REGISTRY_TIMEOUT_SECS`). `update_available` `None` = could not tell (see `error`). A Git-built app answers with an error saying its updates are new commits (the git status); a digest-pinned image is `Some(false)`; a missing `:current` says Deploy it again; an empty registry answer says the image could not be read from its registry.

### `DockerStatus` / `status`

`GET /docker/status`. `installed` = `docker_bin` found; `running` = the daemon answers (`docker version --format {{.Server.Version}}` gave a version).

### `ImageQuery` / `image_info`

`GET /docker/image-info?image=` or `?app=`: what a pulled or built image declares, for the deploy form to fill in the port and folders. `image` is a registry image already pulled to this server (validated by `validate_image`); `app` is an app name, meaning its last build from Git (`vps-app-<app>:build`). Neither: "give image or app"; not found locally: 404.

### Tests

- `image_names_docker_accepts` / `image_names_that_are_refused`: the reference grammar, including refusing flags (`-v`, `--privileged`), uppercase, empty tags, separators like `___`, short digests, systemd `%`/`$`, and `vps-app-other:current`.
- `folders_to_keep`, `volume_names`, `normalize_and_collisions` (slug collision `/app/data` vs `/app-data` refused).
- `limits`: memory and CPU ranges; Pull and Build may not know the port yet, so `validate_spec` accepts `container_port: 0` while `require_port` refuses it; `format_cpus` outputs.
- `saved_settings_get_the_default_limits`: missing keys default to 1024 MB, 1.0 CPU, no folders.
- `unit_publishes_on_loopback_only`: `-p 127.0.0.1:7010:3001`, never `0.0.0.0`, no `--privileged` or `--network`, `ExecStart=... logs --follow`, `Restart=always`; the image is the last argument of the run line, and every line of it but the last ends with a continuation backslash.
- `unit_without_limits_or_folders`: no `--memory`, `--cpus` or `-v`.
- `build_settings`: an image and a build at once is refused; normalization of build paths and args; bad paths refused; settings saved before builds existed still read, as a registry image; a saved build without `dockerfile` defaults to `Dockerfile`.
- `build_paths_stay_in_the_checkout` and `image_info_from_inspect`: see above.

## `agent/src/handlers/files.rs`

The visual filesystem browser backing the panel's `/files` page.

Why this is not just "expose `/`": the agent runs as root with no sandboxing (see `scripts/systemd/vps-panel-agent.service`), so an unguarded file manager would be a root file manager. Three layers keep that from being a footgun:

1. Roots. Browsing starts from a fixed set of named roots (`/srv/apps`, `/var/www`, `/home`, ...), each of which is a jail: every request canonicalises the target and refuses anything that resolves outside its root, so `..` and symlink hops cannot escape. The whole filesystem is reachable only through the explicit `fs` root.
2. A protected list. Paths that hold secrets or hold the system together (`/etc/vps-panel`, `/etc/shadow`, `/usr`, `/boot`, ...) are never writable, in any root, and neither are their ancestors, so "delete /etc" cannot take `/etc/vps-panel` with it.
3. Trash, not `rm`. Deletes move into `/var/lib/vps-panel/trash/` with a manifest, restorable until the 30-day purge collects them.

The source is laid out in sections: path guards, listing, create / rename / move, upload / download, trash.

### `RootDef`

A browsable jail. `path` is the only directory subtree a request scoped to this root may touch; `writable` gates every mutating endpoint.

### `ROOTS`

Order matters: the panel renders the roots screen in this order, and the last entry (`fs`) is deliberately last because it is the opt-in escape hatch, not a place to start. Entries (id, path, writable, description):

- `apps`, `/srv/apps`, writable: "Source trees of every deployed app."
- `drive`, `DRIVE_DIR` (`/srv/drive`), writable: "Your files. Nothing here is read or touched by the panel."
- `www`, `/var/www`, writable: "Document roots for folder-mode sites."
- `home`, `/home`, writable: "Home folders of the Linux users you created."
- `backups`, `/var/backups`, writable: "Archives and dumps written by backup jobs."
- `logs`, `/var/log`, browse-only: "System and service logs. Browse-only."
- `nginx`, `/etc/nginx`, browse-only: vhosts and server config; edit these from Domains so `nginx -t` still runs.
- `fs`, `/`, writable: "Everything. Critical system paths stay locked."

### `PROTECTED`

Paths that may never be written, renamed, moved or deleted, in any root. A path is protected when it IS one of these or lives inside one. Groups:

- Kernel and runtime pseudo-filesystems: `/proc`, `/sys`, `/dev`, `/run`, `/boot`.
- The OS itself (touching these bricks the box faster than anything else on the list): `/bin`, `/sbin`, `/lib`, `/lib32`, `/lib64`, `/libx32`, `/usr`.
- The panel's own state and secrets: `/etc/vps-panel` (holds the agent bearer token) and `/var/lib/vps-panel` (holds `panel.db` AND the trash itself).
- `/var/backups/vps-panel-db-dumps`: the database dumps a backup takes (every database in plain SQL). They used to be under `/var/lib/vps-panel`; the Backups root is `/var/backups`, hence the explicit entry.
- `/var/backups/vps-panel-snapshots`: server snapshots, every secret of the server in one file, handed out only by the audited snapshot download.
- Credentials and keys: `/etc/shadow`, `/etc/gshadow`, `/etc/passwd`, `/etc/group`, `/etc/sudoers`, `/etc/sudoers.d`, `/etc/ssh`, `/etc/ssl/private`, `/etc/letsencrypt`, `/root/.ssh`.

### `KEPT_DIRS`

Directories the server's data and the panel itself live in. Unlike `PROTECTED`, what is in them stays free to manage; the directory itself may not be renamed, moved, deleted or replaced. History: on the `fs` root `/srv/apps` or `/var/vmail` could be trashed whole; restorable, but apps, databases or mail were down until someone did. Every path in `ROOTS` counts as one of these too (`holds_kept_dir`). Entries:

- `/opt/vps-panel`: the panel's own code.
- `nginx_template::ACME_WEBROOT` (`/var/www/vps-panel-acme`): where certificates are issued and renewed through.
- Databases (PowerDNS zones are in MariaDB), Docker apps, mailboxes: `/var/lib/mysql`, `/var/lib/postgresql`, `/var/lib/docker`, `/var/vmail`.
- The mail and DNS servers' configuration, DKIM keys and mail queue: `/etc/postfix`, `/etc/dovecot`, `/etc/powerdns`, `/var/lib/rspamd`, `/var/spool/postfix`.

### `DRIVE_DIR`

`/srv/drive`: general-purpose storage for the operator's own files. `/srv` is the FHS home for site-specific data this system serves, which makes this a sibling of `/srv/apps` rather than a special case. Deliberately NOT under `/var/lib/vps-panel` (protected, and wiped by `uninstall.sh --purge`) or `/home/<user>` (destroyed by `userdel -r` from the Users page). If the drive ever needs its own disk, mount the volume here and nothing in the panel changes.

### Other constants

- `TRASH_DIR` = `/var/lib/vps-panel/trash`.
- `MIN_FREE_BYTES` = 1 GiB: refuse an upload (and a cross-device trash) that would leave the filesystem with less than this free. Everything on the box (mail, Postgres, nginx, the panel itself) shares one partition, so a runaway upload does not just fill the drive, it takes the server down.
- `MAX_UPLOAD_BYTES` = 5 GiB: sanity ceiling for a single uploaded file.
- `TRASH_RETENTION_DAYS` = 30: how long a trashed item survives before the purge loop collects it.
- `MAX_ENTRIES` = 5000: cap on entries returned for one directory; `/var/log` on a busy box and `node_modules` both blow past any sane UI list length.

### Path guards

- `find_root`: unknown id is 400.
- `is_protected`: true when the path is a protected path or lives inside one. Uses `Path::starts_with`, which compares components, not string prefixes (test `protected_matching_is_component_wise_not_string_prefix`: `/usrlocal`, `/etc/vps-panel-backup`, `/booted` merely share a string prefix and are not locked).
- `is_protected_ancestor`: true when the path CONTAINS a protected path. Deleting or renaming such a directory would take the protected path with it, so mutations are refused even though the directory itself is not on the list (e.g. `/etc`, `/var`). A protected path is not its own ancestor; that case is `is_protected`'s job, and double-counting would be confusing.
- `is_top_level`: true for `/` and for top-level directories like `/srv` or `/opt` (at most one normal component). Renaming or deleting one is never something a file manager should do.
- `holds_kept_dir`: true when the path is one of `KEPT_DIRS` or a root path, or contains one.
- `entry_locked`: may not be renamed, moved or deleted: protected, protected ancestor, top level, or holds a kept dir. Feeds `Entry.locked`.
- `guard_write`: the gate for every mutating operation. The root must be writable and the target not locked: it runs `guard_restore` and then refuses a kept dir ("is a folder the server depends on: what is in it can be changed, the folder itself cannot be renamed, moved or deleted").
- `guard_restore`: `guard_write` for putting a trashed item back where it was, without the kept-dir check. One of the `KEPT_DIRS` trashed before they were locked has to be restorable: putting it back is the repair. Still refuses browse-only roots, protected paths, their ancestors and top-level paths.
- `guard_write_into`: the gate for "may I create something inside this directory". Weaker than `guard_write`: a directory can be an ancestor of a protected path (e.g. `/etc`) and still accept a new file next to it. Refuses browse-only roots and protected directories. Nothing may be created directly in `/`: a new top-level directory would immediately be `is_top_level` and therefore undeletable, a one-way door; `/` is for navigating through, not for putting things in.
- `guard_new_entry`: the gate for creating or replacing `dir/name`: `dir` must accept new items (`guard_write_into`) and the item itself must not be a locked path (`guard_write`). History: only `dir` used to be checked, so uploading `passwd` into `/etc` with overwrite replaced `/etc/passwd`, and a folder named `.ssh` could be moved into `/root`.
- `validate_name`: non-empty, not `.` or `..`, no `/` or NUL, no leading or trailing whitespace, at most 255 bytes (test `name_validation_matches_what_linux_allows`).
- `clean_rel`: normalises a caller-supplied relative path. Rejects `..` outright rather than resolving it; canonicalisation is the second line of defence, this is the first. A leading `/` is stripped rather than rejected (the panel sends root-relative paths and an accidental `/` prefix should not 400); `.` segments are dropped; `..` inside a NAME (`a..b`) is a legitimate filename, not traversal.
- `resolve_dir`: resolves to an existing directory inside the root, following symlinks and then verifying the result is still inside the canonical root. This is what stops a symlink in `/srv/apps` pointing at `/etc` from being browsable.
- `resolve_leaf`: resolves to a path inside the root WITHOUT canonicalising the final component. Only the parent is resolved, so a symlink target is never operated on by mistake: renaming or trashing a symlink moves the link, not what it points at.
- `resolve_read_file` (`pub(crate)`): resolves to an existing regular FILE inside the root named `root_id`, canonicalising the LEAF as well as the parent and applying the protected list to the resolved target. It is the read-primitive resolver: a symlink followed here is equivalent to reading its target, so the same guards as `download` apply. Shared by `download` and by handlers in other modules that consume a file the operator staged through /files (e.g. the MariaDB SQL-dump importer in `databases.rs`).

### Moving and the trash disk

- `Item`: a file or folder a handler works on: its opened parent folder (`fs_atomic::Dir`), its name, and the path to show. The guards check the path; everything after that goes through the opened folder, so a path that changes meanwhile is not followed.
- `move_item`: `rename` between two opened folders, falling back to `move_across` when they sit on different mounts. `/home` and `/var` are separate filesystems on plenty of VPS images, and trashing (and restore) must work across that boundary.
- `move_across`: copies to a hidden name in the target folder (`.vps-panel-move.<run>.<uuid>.tmp`), renames it to the real name, then removes the original. So the target is whole or not there. It runs in its own task and goes on when the request ends. An original that cannot be removed completely is a 409 saying the copy is there. `is_abandoned_move`: such a hidden copy made by an earlier run of the agent, removed by the next move or upload into the folder.
- `EXDEV` = 18: what `rename(2)` fails with between two filesystems.
- A move to another filesystem is refused when it does not fit there with `MIN_FREE_BYTES` to spare: `check_fits` for a normal move, `check_fits_in_trash` for the trash. A move within one filesystem is a rename and is not looked at.
- `check_fits_in_trash`: refuses (409) to copy `src` into the trash when that would leave its filesystem, which has `free` bytes left, with less than `MIN_FREE_BYTES`. The message names the free MB and the reserve, and says to empty the trash, free space on the system disk, or delete it from the terminal. The tree is measured on a blocking thread.
- `tree_bytes`: disk space a path and everything in it takes (allocated blocks x 512), symlinks not followed (`symlink_metadata`, and `DirEntry::metadata` does not follow a symlink either). Stops once the total is over `stop_above`: the caller only has to know that it is too much, and the tree can hold millions of files. Unreadable paths count 0. Non-unix stub returns 0.

### Listing

- `RootRow.exists`: false when the directory does not exist on this box (e.g. no `/var/backups` yet); the UI greys the card out. `roots` checks each root's path.
- `Entry` fields: `kind` is `"dir" | "file" | "symlink" | "other"`; `modified` is RFC3339 UTC (seconds); `mode` is the permission bits as four octal digits, e.g. `"0755"`; `link_target` is where a symlink points, verbatim (not resolved); `link_is_dir` is true when a symlink resolves to a directory (the UI still lets you open it, and `resolve_dir` re-checks the jail on the way in); `locked` is true when the entry cannot be renamed, moved or deleted (`entry_locked`).
- `ListResponse`: `path` is relative to the root, forward-slashed, `""` at the root itself; `writable` is true when new items may be created in THIS directory (`guard_write_into` passes); `truncated` is true when the directory holds more than `MAX_ENTRIES` items.
- `list`: uses `symlink_metadata`, not `metadata`, so a broken or hostile symlink still renders as a symlink rather than erroring the whole listing; entries whose metadata cannot be read are skipped. A name that is not valid text is shown with replacement characters and `locked`. Owner and group names are looked up once per id (cache). Sorted directories first (including symlinks to directories), then case-insensitive by name: the ordering every file manager uses, done server-side so the client stays dumb.
- `perm_bits`: rwx bits only (`& 0o777`), so a replaced file does not hand setuid on to new content.
- `give_to_folder_owner`: new files and folders get their parent's owner, so an app's tree stays readable by the `apps` user instead of turning into root-owned islands the service cannot read. Directly in `/srv/apps`, which is root's, a new entry goes to `apps` (`apps::owner_of_new_app_folder`). Best-effort: a failure is not worth failing the whole create over.
- Non-unix stubs (`mode_string` "0000", `perm_bits` 0o644, uid/gid 0, names as numbers, no-op `Dir` calls): the agent only ever runs on Linux (`main.rs` bails on other targets), but keeping the crate type-checkable on a Windows dev box is worth these trivial fallbacks ("six" in the original comment; seven stubs follow it, `owner_uid`, `owner_gid`, `uid_name` and `gid_name` among them), the same trade `fs_atomic.rs` already makes.

### Create / rename / move

- `CreateReq.path`: the directory to create in, relative to the root. `CreatedResponse.path`: the new item's path relative to the root.
- `create_entry` (`mkdir`, `new_file`): `guard_new_entry`, 409 if the name exists; folders are created 0755, files empty with 0644; owner inherited from the parent.
- `RenameReq.path`: the existing item, relative to the root. `rename`: resolves the leaf, `guard_write` on the source; renaming to the same name is a no-op success; 409 if the destination exists. The destination is guarded too: it inherits the source's guard, so renaming cannot be used to walk something INTO a protected location.
- `MoveReq.paths`: items to move, each relative to the root; `MoveReq.dest`: destination directory relative to the root, `""` is the root itself. `MoveResponse.errors`: per-item failures, so a partially-successful drop still reports what landed and what did not instead of failing the whole batch; `ok` is true only with no errors.
- `move_one`: `guard_write` on the source, `guard_new_entry` for the destination name; moving onto itself is a no-op; dropping a folder onto itself or onto one of its own descendants is refused ("cannot move a folder into itself"), since it would otherwise produce an unreachable subtree; 409 if the target exists. Uses `move_item` (cross-device safe).
- `join_rel`: joins a root-relative dir and a name with `/`, trimming slashes.

### Upload / download

- `UploadQuery.path`: the directory to upload into, relative to the root; `overwrite`: replace an existing file of the same name instead of 409ing.
- `available_bytes` (`pub(crate)`): free bytes (statvfs available blocks x fragment size) on the filesystem holding a path. Shared with the SQL-dump importer in `databases.rs`, which refuses an import that could fill the partition (everything on this box shares one). Non-unix: `None`.
- `upload`: streamed upload. The body is the file's raw bytes, no multipart, so the bytes flow browser -> panel -> agent -> disk without any hop buffering the whole file in memory. It writes to a dotfile temp (part file) in the destination directory and renames on completion, so a half-finished 2 GB upload never appears in the listing as a real file, and an aborted one leaves nothing behind (the temp is removed on any error). Refused up front when the filesystem has less than `MIN_FREE_BYTES` free. During the stream, more than `MAX_UPLOAD_BYTES` aborts; free space is re-checked every 8 MiB written rather than per chunk (statvfs on every 8 KB chunk of a multi-GB upload would cost more than the write) and dropping under `MIN_FREE_BYTES` aborts with 409 "ran out of disk space partway through". The file is flushed and fsynced before the rename. A file that is replaced keeps its mode (rwx bits, `perm_bits`) and owner; a new file gets 0644 and the parent's owner. History: every upload used to end up 0644 and owned like the folder, so replacing a 0600 `.env` made it readable by every user on the server.
- `remove_stale_parts`: a part file is the upload's own temporary file, renamed or removed when the upload ends. One whose agent was killed mid-upload (an update, a reboot) used to stay in the folder for good. Part files older than a day (24 h by mtime, regular files only) are removed when the next upload into the same folder starts.
- `is_upload_part`: exactly `.vps-panel-upload.<uuid>.tmp`, the name `upload` gives its part file (test `only_the_uploads_own_part_files_are_recognised`: `.vps-panel-upload.tmp`, `.vps-panel-upload.notes.tmp`, `upload.tmp`, `.env` are not).
- `DownloadQuery.inline`: render in the browser instead of prompting a save, where the type is safe to inline; ignored for everything else.
- `inline_safe`: content types that may be rendered in the panel's own origin: png, jpeg, gif, webp, avif, bmp, x-icon, pdf, text/plain. SVG and HTML are deliberately absent: both can carry script, and serving operator-uploaded script inline from the panel origin is stored XSS against the panel session. They download instead.
- `mime_for`: extension based, case-insensitive; code, config and text extensions (txt, md, log, csv, xml, yaml, yml, toml, ini, conf, sh, rs, ts, tsx, js, jsx, css, sql, env) are `text/plain`; unknown or none is `application/octet-stream`.
- `pct_encode`: percent-encodes for the RFC 5987 `filename*` parameter, so non-ASCII names survive the download instead of being mangled (a newline would otherwise split the header).
- `ascii_fallback_name`: the name for the quoted `filename="..."` form, which cannot carry a quote, a backslash, a control character or non-ASCII without breaking the header; those become `_`. History: an escape character in a file name made the download fail with a 500. `filename*` carries the real name.
- `download`: streamed download in 64 KiB chunks. Unlike every mutating handler, it canonicalises the LEAF as well as the parent (`resolve_read_file`): a symlink is a read primitive, and without following it here, a link in `/srv/apps` pointing at `/etc/shadow` would turn "download" into "exfiltrate". The protected list is then applied to the resolved target. Headers: `Content-Type`, `Content-Length`, `X-Content-Type-Options: nosniff` (without it a browser can decide an "octet-stream" is really HTML and render it, which would undo the `inline_safe` gate), and `Content-Disposition: <inline|attachment>; filename="<ascii>"; filename*=UTF-8''<pct>`.

### Trash

- `TrashMeta`: the on-disk manifest, written next to the payload as `meta.json` (mode 0600). The trash is self-describing: everything needed to restore an item lives in its own directory, so nothing breaks if `panel.db` is rebuilt. `kind` is `"dir" | "file" | "symlink" | "other"`; `original_path` is the absolute path the item came from, for display and restore; `trashed_at` is RFC3339 UTC.
- `TrashRow.days_left`: whole days until the purge loop collects the item; never negative.
- `trash_items` / `trash_one`: ensure `TRASH_DIR` (mode 0700), resolve the leaf, `guard_write`, `trash_path`; per-item errors like `move_items`.
- `trash_system_path` (`pub(crate)`): trashes an absolute path for another feature (e.g. a deleted mailbox's maildir) under the whole-filesystem root (`fs`), with the file browser's own protected-path guard (`guard_write`). It shows up in Files > Trash and can be restored until the purge loop collects it after `TRASH_RETENTION_DAYS`. Returns the trash entry id.
- `trash_path`: moves an already resolved and guarded path into a new trash entry `<TRASH_DIR>/<YYYYmmddHHMMSS>-<8 hex of a uuid>/payload/<name>` (payload dir 0700). The manifest goes in before the item. Written after it, a failed write (a full disk, which is when people delete things) left the item gone from its folder and in no list: an entry without a manifest is never shown, restored or purged. If the move fails, nothing arrived and the entry is dropped; but `remove_dir` only takes an empty payload folder, so nothing that did arrive is lost.
- `trash_list`: collects expired entries on read too (`purge_expired`), so the list is honest even if the agent restarted between purge ticks. No trash directory yet means empty trash, not an error. Entries without a readable manifest are skipped. Sorted newest first.
- `days_left`: rounds UP to whole days. Truncating would show "29 days" the instant something is deleted under a 30-day policy, and "0 days" for anything with hours left; both read as the item expiring sooner than it does. An unparseable timestamp gives 0.
- `is_expired`: older than `TRASH_RETENTION_DAYS`. An unparseable timestamp means a hand-edited or corrupt manifest; it is left alone rather than deleted on a guess.
- `is_safe_trash_id`: 1-64 characters of ASCII alphanumerics and `-`, constrained to what `trash_path` generates (so `../../etc` or `has/slash` are refused).
- `trash_restore`: re-runs the guard on restore (`guard_restore`), because the protected list may have grown, or the original location may now sit inside one. 409 when something already exists at the original path ("rename or move it first"). Moves the payload back with `move_item` and removes the entry.
- `restore_target`: where a trashed item goes back to: its original folder as it resolves NOW (canonicalised), which must still be inside the root, plus its name, which must still pass `guard_restore` there. A missing folder or root is a 409 "no longer exists". History: only the stored path used to be checked, so when a folder on the way had been swapped for a symlink (an app can do that in its own tree), root moved the item to wherever the link pointed. Test `restore_follows_the_folder_as_it_resolves_now`: a folder swapped for a link to `/usr` is refused, as is a folder that is gone.
- `trash_purge_one`: delete one entry by id (404 if missing). `trash_empty`: delete every entry; what cannot be deleted stays in the trash and is named in the 409. `remove_trash_entry` removes the payload first and the manifest last, so an entry that was only partly deleted is still listed.
- `purge_expired`: deletes every trash entry older than `TRASH_RETENTION_DAYS`, and folders without a manifest older than a day by their name (`is_leftover_entry`), logging each purge or failure. A manifest that cannot be read is left alone.
- `ensure_drive_dir`: creates `/srv/drive` (mode 0755) if it is not there yet. Called at agent startup so the Drive root works on boxes installed before it existed, not just fresh ones.
- `purge_loop`: background purge, spawned from `main`. Runs once at boot then every 6h (six hours): frequent enough that a 30-day retention is accurate to within a quarter of a day, cheap enough to be invisible.

### Tests

- `protected_covers_the_path_and_everything_under_it`, `protected_matching_is_component_wise_not_string_prefix` (see `is_protected`).
- `ancestors_of_protected_paths_cannot_be_mutated`: deleting `/etc` would take `/etc/vps-panel` with it; a protected path is not its own ancestor.
- `top_level_directories_are_locked`, `ordinary_app_content_is_not_locked`.
- `clean_rel_rejects_traversal_and_absolute_paths`: leading slash stripped, `..` inside a name allowed.
- `name_validation_matches_what_linux_allows`.
- `read_only_roots_refuse_every_mutation`: the `logs` root.
- `nothing_may_be_created_directly_in_slash`: otherwise the new directory would be top-level, hence undeletable.
- `the_fs_root_still_honours_the_protected_list`.
- `a_new_or_replaced_item_cannot_be_a_protected_path`: `/etc` takes new files (`motd`), but an upload with overwrite must not replace the protected ones in it (`passwd`, `sudoers.d`), nor may `.ssh` be created in `/root`; in Drive a file named `passwd` is fine.
- `folders_the_server_depends_on_are_locked_and_their_contents_are_not`: for every kept dir and root path, trash, rename and move (all through `guard_write`) are refused while what is in it is managed as before (`guard_write_into` on it and `guard_write` on a child pass). They cannot be replaced either: an upload, a new folder or a move onto the name (`/srv` + `apps`, `/var` + `vmail`). Compared by component, like the protected list (`/srv/apps-old`, `/var/vmail/example.com/adrian`, `/var/lib/mysql/shop` are not locked).
- `a_kept_folder_in_the_trash_can_still_be_put_back`: trashed before the folder was locked, restoring it is the repair; the protected list still applies to a restore, and a browse-only root still refuses.
- `scratch_tree` helper: a folder with `files` files of 64 KiB each (half in `sub/deeper`), flushed so their blocks are counted; the content is pseudo-random so it does not compress.
- `tree_size_counts_everything_in_it_and_follows_no_symlink`: total between 4 and 8 files' worth for 4 files; a single file and a missing path; a link to a big folder elsewhere weighs nothing (mv moves the link); counting stops once it is known to be too much.
- `a_cross_device_trash_that_would_fill_the_disk_is_refused`: 2 MB to move; 64 MB above the reserve fits; 1 MB above the reserve, or already under it, does not, and the 409 message says "does not fit" and mentions the terminal.
- `restore_follows_the_folder_as_it_resolves_now` (see `restore_target`).
- `the_drive_root_is_writable_and_ordinary`: it must NOT inherit any of the locks; it is the one root whose whole point is that the operator can do what they like inside it.
- `scriptable_types_are_never_served_inline`: the panel serves downloads from its OWN origin, so an inline SVG or HTML file would run script against the operator's panel session; png, pdf and md are safe to render and are what the preview modal uses.
- `mime_lookup_is_extension_based_and_falls_back`.
- `filenames_survive_the_content_disposition_header`: a newline in a filename would otherwise split the header; the quoted fallback has to be a legal header value whatever the name.
- `trash_ids_are_constrained_to_what_we_generate`.
- `expiry_is_measured_from_the_manifest_timestamp`: 31 days old is expired with 0 days left; 2 days old has `TRASH_RETENTION_DAYS - 2` left; a corrupt or hand-edited timestamp must not be purged on a guess.

## `agent/src/handlers/firewall.rs`

ufw and fail2ban: firewall status, opening and closing ports, fail2ban jails, bans and the operator's fail2ban policy. (The file has no module comment.)

### `PortReq`

`port`, `proto` (default `"tcp"`), and `force`: deny the port although closing it can cut the operator off (see `deny_lockout`), or allow a database port to everyone.

### `status`

`ufw_enabled` from `ufw status verbose` containing `Status: active`. The rules come from `ufw show added`, which lists every queued rule even when ufw is inactive, so a freshly added port always appears; `ufw status verbose` only shows rules when ufw is active. Only lines starting `ufw ` are kept. `fail2ban_active` is `systemctl is-active fail2ban` succeeding. `warnings` is `open_databases` over those rules and the listening ports.

### `DATABASE_PORTS`, `public_rule`, `open_databases`

One warning per database port (3306, 5432, 6379, 9200, 11211, 27017) that is allowed from anywhere. `public_rule` reads a `ufw show added` line: single ports, lists, ranges and "every port" rules, with or without a protocol. A rule limited to a source address or to a private network card is not public, nor are outgoing and `route` rules. `Cards::read` says which cards are public: one with a public IPv4 or IPv6 address, or the one the default route uses (behind NAT that card has only a private address). Every other card is private, and so are the names in `PRIVATE_INTERFACES` (`docker0`, the tailnet and similar) whatever they carry. `eth+` in a rule means every card that starts so. When no public card can be found, only the names decide. The first rule that covers the port decides, as in ufw, so a deny before an allow means closed. `reachable` is true when something listens on that port on a non-loopback address now.

`Rule::parse` reads one `ufw show added` line for all of this file: action, ports (named app profiles through `APP_PORTS`), protocol, source, interface and comment. Outgoing and `route` rules are not read.

### `list_listening_ports` / `split_addr_port` / `extract_process_name`

Parses `ss -tulpnHl`: tcp/tcp6 -> `tcp`, udp/udp6 -> `udp`; the local address column split at the last `:` (brackets stripped); the process name from `users:(("name",...`; duplicates of (proto, address, port) dropped; sorted by port, proto, address.

### `allow`

`ufw allow <port>/<proto>`, which opens the port to every address. A port in `DATABASE_PORTS` needs `force`, otherwise 409 with the reason. Rules the panel makes itself for Docker networks do not go through here.

### `enable_ufw`

Allows SSH first so enabling ufw can never lock the operator out, on whatever port sshd really listens on (`ssh::effective_ports`; 22 used to be hard-coded here), then `ufw --force enable`.

`ssh_ports_to_open` decides per port. A public rule that lets SSH in is enough. When only a rule for some addresses or one private card does, the query `ssh_from` decides: `ask` (the default) is a 409 that names the rule, `anywhere` adds an open rule, `rules` keeps it as it is. With no rule at all the port is opened. Test: `turning_the_firewall_on_asks_when_a_rule_limits_who_can_use_ssh`.

### `deny_lockout`

What closing `port` would cut the operator off from: SSH, or the web ports the panel and every site are served on. `ssh_ports` are the ports sshd listens on. Only TCP counts. Messages: SSH port "Denying it locks you out of SSH."; 80 is HTTP, used by the panel, every site and certificate renewal; 443 is HTTPS, used by the panel and every site, "this panel included".

### `deny`

`ufw deny` replaces an allow rule for exactly the same port. Another public rule that opens the port as well (an app profile, a range, a port without a protocol) used to stay in front of it, so `plan_deny` adds the deny, allows the rest of that rule again piece by piece with its comment, and removes the rule. A rule that cannot be split safely (every port of one public card, a list on one card, a later deny in between) is left alone, and so are rules for one address or a private card. Afterwards the rules are read again, and a port that is still open is an error that names the rule in the way; the deny and the pieces that could be closed stay closed. History: it went straight through for the SSH port and for 80 / 443; now those need `force`, otherwise 409 with the `deny_lockout` reason.

### `plan_ssh_port`, `SshPortRules`, `rule_for_ssh`

The firewall side of an SSH port change (`ssh.rs`). `open_new` copies every rule about the old port to the new one, limits, addresses and comments included, before sshd moves; with no rule and ufw off it allows the new port, for when ufw is switched on later. A rule it cannot read, a rule ufw does not take, or a rule that blocks the new port refuses the change and takes back what was added. `close_new` undoes it when sshd did not move, `close_old` removes the rules that were only for the old port once it did.

### `jails`

Lists the jails from `fail2ban-client status`, then each jail's `Banned IP list:` and `Total failed:`; a jail whose status fails is skipped.

### `parse_jail_list`

The jails fail2ban runs, from the `Jail list:` line of `fail2ban-client status`, comma separated and trimmed.

### `require_running_jail`

`fail2ban-client set <jail> ...` is only sent for a jail fail2ban runs (validated name, then present in `parse_jail_list`). Reason: `set logtarget <target>`, `set dbfile <file>` and `set loglevel <level>` are commands of their own, so with one of those names in the jail's place an unban changed that setting of the server (its log went to a file called `unbanip`).

### `unban`

`require_running_jail`, valid IP, then `fail2ban-client set <jail> unbanip <ip>`.

### `unban_all`

Unbans every address the jail lists (`banned_in`, 100 per `unbanip` call), then restarts fail2ban and reads the list again: an address still on it is an error. Restart, not reload, so the failure counters that can re-trigger a ban in seconds are gone too. The UI confirms before calling. Meant for "I've fixed the misconfigured client, let everyone retry", for example after a mail client's retries banned the operator's home or phone addresses.

### `failed_by_ip`

`GET` per-IP failure breakdown for a jail, derived by parsing `/var/log/fail2ban.log` and `/var/log/fail2ban.log.1` for `[<jail>] Found <ip>` entries. Returns distinct source IPs sorted by attempt count descending (then latest first), with the most recent timestamp each was seen at, capped at 100 rows to keep the response bounded on a server under heavy brute-force. Lets the operator see who contributes to a jail's total failed count without grepping the log by hand. Details: lines look like `... [dovecot] Found 203.0.113.5 - 2026-05-24 13:27:45`, so everything after the IP is stripped; `fail2ban-client status` reports per-IP attempts through these `Found` matches, which are what build toward the ban threshold. The timestamp is the first 19 characters of the log line (`YYYY-MM-DD HH:MM:SS`). The latest timestamp is kept; the log is append-only and read top to bottom, so every line is at least as new as the previous (a string compare guards it anyway).

### `OPERATOR_IGNOREIP_PATH`, `POLICY_PATH`, `KNOWN_JAILS`, `RETIRED_JAILS`

- `OPERATOR_IGNOREIP_PATH` = `/etc/fail2ban/jail.d/zz-vps-panel-operator.conf` (the ignoreip mirror, `sync_operator_ignoreip`).
- `POLICY_PATH` = `/etc/fail2ban/jail.d/zzz-vps-panel-policy.conf`, the wizard policy file. It sorts AFTER `zz-vps-panel.conf` (the base install file) and AFTER `zz-vps-panel-operator.conf`, so fail2ban applies it last and the operator's choices win for `[DEFAULT]` thresholds and which jails are enabled. The triple-z prefix is deliberate: `-` (0x2D) sorts before `.` (0x2E), so `zz-vps-panel-policy.conf` would be loaded BEFORE `zz-vps-panel.conf` and the base file would override it. `zzz-` is the simplest fix that keeps the `install.sh` filename unchanged.
- `KNOWN_JAILS` = `sshd`, `postfix-sasl`, `dovecot`: the jails the wizard surfaces as toggleable. `install.sh`'s base file enables all of them by default; the policy file writes an explicit `enabled = true|false` for every one so unchecking a jail in the UI actually disables it; this keeps the operator's choice meaningful.
- `RETIRED_JAILS` = `nginx-http-auth`, `nginx-limit-req`: jails the panel used to enable that can never ban anyone (nothing in its nginx uses basic auth or `limit_req`, and nginx logs to files the systemd backend never reads). Never written, even when an old saved policy lists them; such a policy is accepted and the jail dropped.

### `Fail2banPolicyReq` / `set_fail2ban_policy`

`bantime`, `findtime`, `maxretry`, `jails`. Writes the operator's fail2ban policy to `POLICY_PATH` (mode 0644) and reloads fail2ban. Idempotent. Sorts after the base file so it wins on conflicts, and preserves the dovecot per-jail safety overrides shipped with the base config. The doc comment put it as "this file does NOT set `[dovecot]`"; precisely, the only key it writes under `[dovecot]` is `enabled` (from `KNOWN_JAILS`), never the dovecot safety overrides. Goes through `apply_fail2ban_file`.

### `apply_fail2ban_file`

Writes one of the two files above, checks the configuration (`fail2ban-client -t`) and reloads, not restarts, so existing bans persist. When fail2ban is not running, the file waits for its next start. When fail2ban does not accept the file, the one before goes back and the save is an error; when the old file does not pass either, another fail2ban file is wrong, the new one stays and the error says so.

### `policy_body`

The policy file for a request, or why it is refused. A jail name becomes a `[section]` with `enabled = true`, so only jails the panel knows are taken: `DEFAULT` there switched on every jail fail2ban ships, and `INCLUDES` is special to its config parser too. Checks: durations via `validate_duration`, `maxretry` 1..=1000, each jail in `KNOWN_JAILS` or `RETIRED_JAILS`. The file starts with a comment header (operator policy written by the first-run setup wizard / Settings page; edits are overwritten on the next save from the panel UI; it sorts after `zz-vps-panel.conf` and `zz-vps-panel-operator.conf` so its `[DEFAULT]` values win over the base file's defaults but do not clobber the dovecot per-jail overrides), then `[DEFAULT]` with `bantime`, `findtime`, `maxretry`, then explicit `enabled = true|false` for every known jail so unchecking a box in the wizard actually turns the jail off.

### `validate_duration`

fail2ban accepts seconds (an integer) or an integer with a unit suffix `s`, `m`, `h`, `d`, `w` (examples `600`, `10m`, `1h`, `2d`). Anything else is rejected to keep the conf parseable; 1..=16 characters.

### `sync_operator_ignoreip`

Reads `panel.ip_allowlist` from the panel SQLite DB and mirrors those IPs into the dovecot jail's `ignoreip`, so the operator can never lock themselves out by misconfiguring a mail client during setup. Writes `OPERATOR_IGNOREIP_PATH` (mode 0644) and reloads fail2ban. Idempotent: safe to call on every `settings.ip_allowlist` write. The `ignoreip` always starts with `127.0.0.0/8 ::1 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16`, then the allowlist entries. The override targets the `[dovecot]` jail, not `[DEFAULT]`, because fail2ban resolves a jail-specific `ignoreip` over the default: a `[DEFAULT]` override in a separate jail.d file does NOT merge into a dovecot `ignoreip` already set in another file (confirmed empirically in the field). The written file repeats this in its own comment (mirrored from panel.db, regenerated by the agent whenever the panel writes the setting, prevents lock-out while debugging mail clients, targets `[dovecot]` because the jail-specific ignoreip supersedes the default rather than merging). Goes through `apply_fail2ban_file`.

### `read_operator_allowlist`

Mirrors the pattern of `ssl::resolve_acme_email`: read the single `settings` row `panel.ip_allowlist`, treating "row missing" as an empty value; then `allowlist_entries`.

### `allowlist_entries`

The entries of a stored `panel.ip_allowlist` (split on commas and whitespace) that are an IP address or a CIDR range, normalized by `panel_access::parse_entry` and deduplicated. The rest is left out and logged as a warning. Reason: the list used to go into `ignoreip` as stored, and the panel checking it on save does not cover a row saved before it did, or anything else that writes `panel.db`.

### Validators and parsers

- `validate_proto`: `tcp` or `udp`. `validate_jail`: `^[a-zA-Z0-9_.-]{1,64}$`. `is_valid_ip`: parses as `IpAddr`.
- `parse_field_list`: the values after `key` on its line, everything after the key. Not the text up to the next colon: that cut a banned IPv6 address down to its first group (`2001`), which showed in the list and could not be unbanned.
- `parse_field_int`: the integer after the first `:` on the key's line, 0 otherwise.

### Tests

- `database_ports_allowed_from_anywhere_are_reported`: rule forms that open a database port and forms that do not, the order of a deny and an allow, and `reachable`.
- `a_database_port_is_not_opened_to_everyone_without_a_confirmation`.
- `denying_the_ssh_or_web_ports_needs_force`: sshd moved to 2222, so that port is guarded and 22 no longer is; 80 and 443 need force; nothing listens for these over udp, so udp is never guarded; `PortReq` defaults (`force` false, `proto` tcp).
- `policy_only_takes_the_jails_the_panel_knows`: the only `[DEFAULT]` section is the thresholds and it never gets `enabled` (the string `[DEFAULT]` appears twice because the header comment names it; `enabled` appears exactly 3 times); `DEFAULT`, `INCLUDES`, `default`, `recidive`, an injected `sshd]\n[DEFAULT` and `""` are refused; a retired jail in an old saved policy is dropped, not refused.
- `running_jails_from_the_status_output`: the names an unban must not be sent for (e.g. `logtarget`) are never in the parsed list; empty lists parse empty.
- `trusted_ips_that_are_not_addresses_stay_out_of_ignoreip`: hostnames, `[sshd]` fragments and `/33` are dropped, IPv6 CIDR lowercased, duplicates removed.
- `banned_list_keeps_ipv6_addresses_whole`.

## `agent/src/handlers/hostname.rs`

The server's own hostname (what `hostname` prints, the shell prompt, log lines). Separate from `PANEL_HOST`, the public web and mail name. Setting it is `hostnamectl` plus the two things a bare `hostnamectl set-hostname` leaves out: the `127.0.1.1` line in `/etc/hosts`, and a cloud-init drop-in, because Ubuntu's `cloud.cfg` says `preserve_hostname: false` and cloud-init puts the provider's name back at every boot.

### `Paths`

`Paths::system()`: `hosts` = `/etc/hosts`; `cloud` = `/etc/cloud`, cloud-init's directory (the drop-in is written only when it exists); `cloud_dropin` = `/etc/cloud/cloud.cfg.d/zz-vps-panel-hostname.cfg`, named to sort after every `NN_*.cfg` in `cloud.cfg.d` so its values win. A struct so tests could point elsewhere.

### `HostnameStatus` / `get`

- `hostname`: the static hostname (`/etc/hostname`), the name after a reboot; falls back to the running name when the file is missing or empty.
- `running`: the running kernel's hostname (`/proc/sys/kernel/hostname`).
- `cloud_init`: cloud-init is installed (`/etc/cloud` is a directory), so it resets the hostname at boot unless told not to.
- `preserved`: the panel's cloud-init drop-in is in place.

### `SetHostnameResp` / `set` / `apply`

`steps` lists what was changed, one line per step. `apply`, in order:

1. `hostnamectl set-hostname <name>`: sets the static and running hostname in one go (always reported).
2. `/etc/hosts` rewritten with `hosts_with` (mode 0644) only when it changes; a missing file counts as empty.
3. When cloud-init is installed, the drop-in written (mode 0644) only when its content differs; reported as "<path>: preserve_hostname: true".

So saving the same name again reports only the hostnamectl step (test `renames_the_machine_and_puts_it_back`).

### `normalize`

Lowercase, trimmed, without a trailing dot. RFC 1123 labels (letters, digits, hyphens, no leading or trailing hyphen, 1-63 characters each, dots between), at most 64 characters overall (the kernel's limit), not an IP address, and not `localhost` or `localhost.*` ("pick a real name, not localhost").

### `hosts_line`

`127.0.1.1 <fqdn> <short>\n`: Debian's convention, and what cloud-init's template writes. A name without dots is listed once (`127.0.1.1 <name>\n`).

### `hosts_with`

`/etc/hosts` with a `127.0.1.1` line naming this server. The first existing (non-comment) `127.0.1.1` line is replaced where it is; further ones may be aliases the operator added, so they stay. Without one, it goes right after the `127.0.0.1` line, or at the end (adding a newline first if the file does not end with one). Every other line is kept byte for byte. Idempotent.

### `cloud_init_conf`

Keeps cloud-init from putting the provider's hostname back at boot: `preserve_hostname: true`, `hostname: "<short>"`, `fqdn: "<name>"`, under the header `# Managed by vps-panel (Settings > Server > Server hostname).`. `hostname` and `fqdn` are set because, when the provider has cloud-init manage `/etc/hosts` (`manage_etc_hosts`), it takes the names for the `127.0.1.1` line from them.

### Tests

- `normalizes_and_refuses_what_is_not_a_hostname`: 63-character label ok, 64 not; 65 characters overall refused; underscores, spaces, IPs, `localhost`, `localhost.localdomain` refused.
- `replaces_the_127_0_1_1_line_where_it_is`: the Ubuntu cloud image (cloud-init template) and WSL layouts; only the first `127.0.1.1` line is ours, a later alias and a commented one stay; idempotent.
- `adds_the_line_after_localhost_or_at_the_end`: including a file without a trailing newline, one without `127.0.0.1`, and an empty file.
- `cloud_init_keeps_the_name`.
- `Restore`: a drop guard that puts the machine's hostname, `/etc/hosts`, `/etc/machine-info` and the cloud-init drop-in back even when an assert fails.
- `renames_the_machine_and_puts_it_back`: `#[ignore]`, root only: it renames this machine for a moment, then puts everything back (`cargo test -- --ignored`). Checks `/etc/hostname`, the kernel name, exactly one `127.0.1.1` line, `hostname -f` resolving to the FQDN, the drop-in when cloud-init is present, and that saving the same name again changes no file.

## `agent/src/handlers/ipv6.rs`

IPv6: the server's address and the default for new domains (`GET /ipv6/status`, `PUT /ipv6/settings`; panel.db settings `ipv6.address` and `ipv6.new_domains`), and the per-domain switch (`GET|PUT /dns/zones/{name}/ipv6`). `server_ip.rs` has the rule for the address in effect (`Ipv6Facts::in_effect`); `dns.rs` has what on and off mean for a zone's records and where the choice is stored. The checks here only report: a warning or a failure never stops the operator from switching IPv6 on.

The source is laid out in sections: settings, `GET /ipv6/status`, `PUT /ipv6/settings`, `GET /dns/zones/{name}/ipv6` (with the per-domain checks), and the step at start (`migrate_at_startup`).

### Constants and shared state

- `LOCK`: one change to the IPv6 settings or a domain's switch at a time (held by `put_settings` and `put_zone`).
- `ADDRESS_KEY` = `ipv6.address`, `NEW_DOMAINS_KEY` = `ipv6.new_domains`, `MIGRATED_KEY` = `ipv6.migrated` (set once the step at start has run), `IN_DNS_KEY` = `ipv6.address_in_dns` (the address the DNS records were written with).
- `CHECKS_TIMEOUT` = 20 s: all checks of one domain together.
- `TOOL_TIMEOUT` = 8 s: `nginx -T`, and one query to PowerDNS (`dig`).
- `PDNS_CONF` = `/etc/powerdns/pdns.conf`.

### Response types

- `Ipv6Status`: `address` is the server's IPv6 address in effect (`None` when there is none); `source` (`Ipv6Source`, serialized lowercase: `none`, `interface`, `hostname`, `setting`); `setting` is `ipv6.address` as stored (`""` = automatic); `candidates` (`Ipv6Candidate`: address, device, note); `new_domains` `"on"|"off"`; `domains_on`, `domains_total`, `notes`.
- `DomainIpv6`: `domain`, `enabled`, `address`, `can_enable` (false only when there is no server address at all), `records` (`dns::Ipv6Record`, serialized with `type`), `checks` (`MailCheckItem`), `notes`.
- Test `the_json_is_the_contracts` pins the exact JSON of both, which the panel depends on.

### Settings

- `read_setting`: one `settings` row, `None` when missing.
- `write_settings`: writes settings in one transaction: `Some(value)` sets it (upsert), `None` deletes it. The `settings` table is the panel's; it is created here the same way (`key TEXT PRIMARY KEY, value TEXT NOT NULL`) when the panel has not done so yet.
- `wanted_address`: the address a PUT asks for: `""` (blank) for automatic, else one of this server's addresses (on its interfaces), normalised (`server_ip::parse_ipv6`, so `[...]` brackets and uppercase or expanded forms are accepted). Errors: not an IPv6 address; not an address of this server, listing the choices ("Choose one of: ...") or saying the server has no global IPv6 address.
- `wanted_new_domains`: `on` / `off` (trimmed) or absent; anything else is 400.

### `GET /ipv6/status`

- `candidate_note`: the note next to an address the operator can choose: "the panel hostname's AAAA record points here" and/or "a private address (fc00::/7), not reachable from the internet", joined by `; `.
- `ZoneCounts`: what the zones say about IPv6, for the notes: `on` (names), `total`, and `partial`: zones that count as off without a stored choice but have AAAA records for this server elsewhere than at their apex. `zone_counts` builds it from `dns::ZoneIpv6` (`enabled`, `stored`, `own_aaaa`).
- `status_notes`: the plain sentences under the address. Only what needs saying: why there is no address, what the operator should know about mail, zones that need a decision. In order: a chosen address that is no longer on the server (choose another one, or Automatic); with nothing chosen, a panel hostname AAAA for an address not on this server (e.g. the hostname behind a proxy), which is not used; with no address and nothing chosen, either "no public IPv6 address" (it shows up once the provider gives one and it is configured) or "more than one IPv6 address, choose the one to publish in DNS"; when the address comes from the only public interface address, that outgoing mail does not use it until it is chosen here (or the panel hostname has an AAAA record for it), and then only once its check passes (Settings > Mail); zones with IPv6 on but no address in effect (their records are not changed); partial zones, which stay as they are until the operator switches IPv6 on (to complete them) or off (to remove them) on the domain's page.
- `build_status`: gathers `server_ip::ipv6_facts` and `ipv6_devices` concurrently; zone states via `dns::zone_ipv6_states`; a failure to read the zones adds the note "The DNS zones could not be read".
- `status`: the `GET /ipv6/status` handler.

- `note_address_in_dns` (at start and with every status): notes the address in effect as `ipv6.address_in_dns`, and keeps the old one for as long as DNS records name it. When the two differ, `moved_note` says the server's address changed and how to move the records: save the new address in Settings, or press Reconcile on a domain. Until then the old address counts as this server's own.

### `PUT /ipv6/settings`

- `refuse_clearing`: the 409 for an address change that leaves no address while zones have IPv6 on: their records would point at nothing that is this server. Says to choose an address, or switch IPv6 off for them first (Domains > the domain > IPv6).
- `put_settings`: body `{ address?: string, new_domains?: "on" | "off" }`, under `LOCK`. When the address in effect changes, the records of every zone with IPv6 on move to the new address, in one transaction with the setting (`dns::move_zones_ipv6`, which writes the settings inside it and calls a rollback closure that writes back the previous values, logging a warning if that fails). For the move the old address stays counted as this server's (added to `own_v6`), so its records are recognised and replaced. Clearing to no address while zones are on is refused (`refuse_clearing`). Without a move, the settings are written directly. After an address change, outgoing mail is told: `mail_ip::ensure_at_startup` is spawned so it looks at its address again. Returns the new status. Saving also moves the records when DNS still names an earlier address, even though the setting itself does not change.

### `GET /dns/zones/{name}/ipv6` and the checks

- `NginxServer`: one `server` block of nginx's configuration: its names, and whether one of its `listen` lines is an IPv6 one (an address starting `[`).
- `nginx_servers`: the server blocks in `nginx -T` output. Each file is printed after a `# configuration file <path>:` line with its braces balanced, so the depth count starts again there (and an unclosed block is closed). Quoted strings and comments are left out before braces are counted. Only directives at the block's own depth count; names are lowercased.
- `server_name_covers`: does a `server_name` entry cover this name? Exact, `*.zone` (subdomains only) and `.zone` (the zone and its subdomains); regular expressions are not followed.
- `web_item`: the web server check: every name of the zone that nginx serves must have an IPv6 listen line in each of its server blocks, or over IPv6 it reaches whichever site nginx answers with by default. Names nginx does not serve are skipped ("nothing to check" when none is served). The warning says to save the site again under Domains to rewrite its configuration.
- `web_check`: runs `nginx -T` within `TOOL_TIMEOUT`; nginx not installed, unreadable config or a timeout are warnings ("Not checked: ...").
- `pdns_local_addresses`: the addresses in pdns.conf's last `local-address` line (comma or space separated), `None` without one.
- `pdns_listens_ipv6`: does PowerDNS listen on IPv6 at `addr`? `::` is every IPv6 address; `[addr]:port` forms are unwrapped.
- `nameserver_item`: with no name servers that are names in this zone, nothing to check (IPv6 on gives them no AAAA record). Unreadable pdns.conf is a warning. No `local-address` line means PowerDNS listens on every address: OK. IPv4-only `local-address` is a warning: IPv6 on gives the name servers an AAAA record, so resolvers that ask over IPv6 get no answer; the panel's update adds IPv6 to that line, or add `,::` yourself and restart pdns. Listening but not answering just now (`answered == Some(false)`) is a warning to check `systemctl status pdns`; not asked (no dig) counts as OK, the configuration being enough.
- `pdns_answers`: asks PowerDNS for the zone's SOA at the address (`dig +short +time=2 +tries=1 +norecurse @<addr> <zone> SOA`, within `TOOL_TIMEOUT`). `None` when that cannot be tried (no dig); a timeout or error is `Some(false)`.
- `public_item`: public DNS is told apart for on and off. On: OK when the AAAA includes the address; a different AAAA warns that resolvers follow within about an hour and, if it stays, the zone is not served by this server's name servers; none yet warns that it can take up to an hour. Off: still having this server's AAAA warns that it goes once resolvers forget it, within about an hour; a foreign AAAA or none is OK. A failed lookup is a warning.
- `address_item`: "Address on this server". No address is a Fail: a chosen address gone (with `dns::SET_ADDRESS`, which tells the operator to choose this server's IPv6 address under Settings > DNS & SSL > IPv6), no public address, or more than one (with `SET_ADDRESS`). Otherwise OK with the device and where the address comes from: the address chosen under Settings > DNS & SSL > IPv6, the panel hostname's AAAA record, or the only public IPv6 address.
- `zone_checks`: will IPv6 work for this domain? The address item first; without an address nothing else runs. Then, concurrently and bounded by `CHECKS_TIMEOUT`: the web check over the zone's AAAA names, the name server check (dig only when the config could listen on the address), the reverse DNS items for a mail domain only (`mail_check::reverse_dns_items` with the HELO name from `mail_ip::mail_addrs`; ids such as `ptr`), and the public DNS check. A missing tool is a warning, never an error; a timeout adds one "The checks took too long" warning.
- `zone_notes`: the sentences under a domain's switch: the plan's skipped notes; no address to publish; a zone that counts as off because its apex has no AAAA for this server while other names have one (they stay until the operator decides); the panel hostname being in this zone (outgoing mail uses IPv6 only while that name has an AAAA for this server, Settings > Mail); for a mail domain, that its SPF record lets this server send over IPv6 when on, or that its mail goes out over IPv4 only while off.
- `domain_ipv6`: gathers IPv6 facts, IPv4 facts and devices concurrently, builds `dns::own_addrs_from`, the zone view (`dns::zone_ipv6_view`), the checks and notes (using `server_ip::panel_host_now`).
- `zone_name`: trimmed, trailing dot removed, lowercase.
- `get_zone`: `GET /dns/zones/{name}/ipv6`.

### `put_zone`

`PUT /dns/zones/{name}/ipv6` with `{ enabled: bool }`, under `LOCK`. Switching on with no server address is a 409 (with `SET_ADDRESS`). The zone's records change and the choice is stored in one transaction (`dns::set_zone_ipv6`); counts of added, updated, removed and SPF changes are logged. After the switch, Postfix is settled again (`mail_ip::ensure_at_startup` spawned), after every switch, not only for a mail domain: the zone may hold the name Postfix introduces itself with, and without its AAAA mail has to go back to IPv4 (`mail_ip::gather_addrs`). For a mail domain the per-domain mail routing (`mail_ip.rs`) is rebuilt right away: switched off, the domain is held to IPv4 at once; switched on, it is let go as soon as public DNS shows its new SPF record, looked at now and again after the record's TTL: the SPF record's TTL is an hour, so public resolvers show the new one by then: the spawned task sleeps 3700 s and runs `ensure_at_startup` once more.

### The step at start

- `migration_decision`: the decision of the one-time step. `published`: the address the old rule gives (the panel hostname's AAAA, on an interface). `aaaa_published`: a zone has an AAAA for it. `aaaa_own`: a zone has an AAAA for any address on the interfaces (`None`: MariaDB not reachable). Result `Some(true)`: store `new_domains = on`; `Some(false)`: nothing to store; `None`: not known yet, try again. When zones name this server but the hostname's AAAA was not found, the lookup may have failed at boot, so it is asked again a few times (decides `Some(false)` only on the last try).
- `migrate_at_startup`: runs at every agent start until it has decided once. A server that publishes IPv6 today (the panel hostname's AAAA is on an interface and a zone has an AAAA for it) gets `ipv6.new_domains = on`, so new domains keep getting IPv6 as they did. Nothing else changes: no zone is rewritten, and a zone without a stored choice keeps what it has (`dns::ipv6_enabled`). An operator's own choice of `new_domains` is never replaced (`INSERT OR IGNORE`). Recorded in `ipv6.migrated` (an RFC3339 timestamp, in the same transaction). Up to 6 tries, 10 s apart; undecided (MariaDB not reachable) logs a warning and tries again at the next start. Nothing is created when MariaDB or the pdns database are not there yet. It also stays undecided while the addresses of this server cannot be read, or while an AAAA record names the hostname's address and no interface has it yet.

### Tests

- `the_step_at_start_keeps_ipv6_for_new_domains_only_where_it_is_published_today`: published and a zone has it -> on; published but no zone has an AAAA for it -> nothing to keep; MariaDB not reachable -> ask again (and at the next start); no published address and no zone names this server -> decided off; zones name this server but the lookup found nothing -> retried before deciding off on the last try.
- `an_address_must_be_one_of_this_servers`: blank is automatic, normalisation, the exact refusal texts, `refuse_clearing(3)` wording.
- `the_status_notes_say_why_there_is_no_address_and_what_mail_does`: several addresses with nothing chosen and no hostname AAAA; none at all; the panel picked the only one, so mail does not use it by itself; the hostname's AAAA is on the server, so nothing to say; a chosen address that has left; the hostname behind a proxy (`2606:4700::1`); zones on with no address; zones with IPv6 records but off.
- `zones_are_counted_and_the_ones_that_need_a_decision_named`.
- `candidates_say_which_one_the_panel_hostname_names_and_which_are_private`.
- `nginx_server_blocks_are_read_with_their_names_and_ipv6_listeners`: braces in quoted strings and in comments are ignored, per-file depth reset, unclosed last block, wildcard and leading-dot names, and `web_item` outcomes.
- `powerdns_answers_over_ipv6_when_its_local_address_has_it`: with no dig to ask with, the configuration is enough; name servers elsewhere means nothing of theirs changes (OK).
- `public_dns_is_told_apart_for_on_and_off`, `the_address_item_says_where_the_address_comes_from`, `the_json_is_the_contracts`.

Tests against a real MariaDB (`real_state` builds an `AppState` on a scratch dir and URL; `rows` returns the (name, content) of a zone's records of one type, sorted; `sql`, `add`, `named`, `create` are helpers):

- `real_mariadb_zones_follow_their_ipv6_switch`, `#[ignore]` ("needs a scratch MariaDB and a stand-in for ip"). It exercises the zone functions and the endpoints against a real MariaDB with the pdns schema, on a scratch server, never the system's one (it asserts the URL is not the system socket or port 3306, and that `MAIL_CONFIG` is not under `/etc`). `ip` must be a stand-in that prints `eth0` with `198.51.100.127`, `2001:db8:1::1` and `2001:db8:1::2`, and `MAIL_CONFIG` a copy of `/etc/postfix` (switching a mail domain rebuilds the mail routing). Run with:

  ```
  IPV6_TEST_MARIADB=mysql://root@127.0.0.1:33099/ IPV6_TEST_DIR=<scratch dir> \
  PATH=<dir with the fake ip>:$PATH MAIL_CONFIG=<copy of /etc/postfix> \
  cargo test --manifest-path agent/Cargo.toml -- --ignored real_mariadb
  ```

  It runs on a thread with a 64 MiB stack: the one long async fn's frame in a debug build is larger than a test thread's stack.
- What `real_mariadb_run` pins, in order: the step at start on a server without a pdns database is decided (nothing published), recorded, and creates nothing (no `pdns` database); a mail domain `mail.test` is set up (the `mail.virtual_domains` table install.sh makes); with two addresses and no AAAA for the panel hostname, none is in effect and the note says more than one; switching a zone on then is a 409 pointing at Settings > DNS & SSL > IPv6 and publishes nothing; an address that is not this server's is refused; new domains are off by default, on when asked, and on by default once `new_domains` is set; in `off.test`, a zone with a hand-edited SPF record, a site and a `www` pointing elsewhere over IPv6, switching on adds this server's AAAA records (apex, mail, ns1, ns2, shop) next to the foreign `www`, and adds `ip6:` to the operator's SPF; Reconcile with IPv6 on adds nothing more and removes nothing, and an AAAA the operator deletes in a zone with IPv6 on comes back with Reconcile (on means it is there); switching off removes this server's AAAA records while the foreign one and the operator's SPF record stay exactly as they were; Reconcile with IPv6 off adds none back, and an AAAA for this server added by hand in a zone with IPv6 off is what Reconcile removes (reported as `AAAA shop.off.test → <address>`); for a mail domain Reconcile writes its SPF record whole, without `ip6` while off and with it once on, while the switch edits only the term, and a mail domain gets the reverse DNS (`ptr`) check; certificate preflight (`dns::ensure_subdomain_records`) gives a new name its AAAA in a zone with IPv6 on and only its A in one with IPv6 off; a site's A record as the panel creates it brings its AAAA with IPv6 on, none with IPv6 off, and an A pointing elsewhere brings none; when the panel puts back a replaced site's A and then its AAAA, the AAAA is not doubled; the panel hostname task (`dns::point_name_here`) adds the AAAA where IPv6 is on and removes this server's where it is off; a mail zone from before the choice existed, written while IPv6 was published but never reconciled (AAAA for mail and a site, `ip6` in SPF, none at the apex), counts as off and keeps all of it through Reconcile and the panel hostname task, gets the "until you decide" notes, and is not held to IPv4 by outgoing mail because no choice is stored (`dns::zones_stored_off`); the zone list marks which zones have IPv6 on, a zone from before the choice existed counting by its apex; a new address moves the records (and SPF) of every zone with IPv6 on in one go and leaves zones with IPv6 off untouched; going back to automatic with two addresses means none and is refused while zones have IPv6 on; deleting a zone takes its stored choice (domainmetadata) with it; the step at start on a server that publishes IPv6 today (the panel hostname, here an address literal, is on an interface and a zone has its AAAA) stores `on`, runs once only, and never overrides the operator's own choice, including one made before the step ran.

## `agent/src/handlers/logs.rs`

`GET` log streaming for a systemd unit as Server-Sent Events (the panel's Logs page). (The file has no module comment.)

- `LogQuery.lines`: how many past lines to send first; default 200 (`default_lines`), capped at 2000.
- `stream`: refuses a unit name that is not `systemd::is_safe_unit_name`. Spawns `journalctl -u <unit> -n <lines> -f --no-pager --output=short-iso` with stdin null, stdout piped and stderr discarded, and yields each line as an SSE event named `line`; the stream ends when journalctl's output ends or errors, and the child is killed. The child is spawned with `kill_on_drop(true)`: when the viewer disconnects, the SSE stream is dropped before the loop ends, and without it the `journalctl -f` child lived on until the unit happened to log again. Keep-alive every 15 s.
