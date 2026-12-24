# Server reset

Settings > Server > Reset server: wipe chosen parts of the server. Every file of the feature is described here.

## `agent/src/handlers/server_reset.rs`

`POST /server-reset` takes a `ResetPlan` (unknown fields are refused) and returns a task id; the task kind is
`system:server-reset`, and only one runs at a time. It refuses while a server snapshot, a transfer, a backup or a restore runs,
and none of those start while it runs.

- `check_plan`: an empty plan and plans over `MAX_ITEMS` (5000) are refused, and so is any one-click install that
  `quick_install::uninstall_refusal` refuses (MariaDB, nginx, unknown slugs).
- `run` does not re-implement any deletion: it calls the same handler functions the UI calls one item at a time
  (`apps::delete`, `sites::delete`, `dns::delete_zone`, `mail::delete_mailbox`, `databases::delete_*`,
  `postgres::delete_*`, `ssh::remove` and `system::delete_system_user` (with the home folder) without `force`, ...), so
  each keeps its own checks: the panel host's site, reserved databases and roles, root, and an SSH key
  or Linux user whose removal would lock SSH out are refused and logged as FAILED. An app that is removed while its folder stays (its folder is outside `/srv/apps`, or could not be removed) is a failed step too, with the reason. A failed step never stops the rest.
- Order: cron jobs, apps, sites, mail forwarders, mailboxes, DNS zones, MariaDB databases then users, PostgreSQL
  databases then roles, SSH keys, Linux users, one-click installs (pgvector before PostgreSQL), Docker cleanup,
  Docker engine, server snapshots, backups, Drive, trash. Databases go before their engine is uninstalled, the
  Docker engine after every container, and the trash last because deleted mailboxes land there.
- `Steps::step` boxes each step's future. Without it the `run` future holds every handler's future inline and
  overflows a tokio worker stack in a debug build.
- `docker_prune` is `docker system prune -a -f --volumes`, skipped when no Docker daemon answers.
- `empty_dir` removes every entry of `/srv/drive` without following symlinks.
- Tests: an empty plan, core packages and unknown fields are refused; a valid plan counts its items.

## `agent/src/handlers/quick_install.rs` (uninstall)

`uninstall(slug, log)`: the Docker installs remove their container and named volumes; Redis, PostgreSQL (with
`/var/lib/postgresql` and `/etc/postgresql`), pgvector and Tailscale (after `tailscale logout`, and with its forwarding setting) are purged with
`apt-get purge` of the installed packages matching their name, then `autoremove`. Docker is purged (with
`/var/lib/docker` and `/var/lib/containerd`) only when no container is left; when `docker ps` fails the
container folders on disk are counted instead, so a stopped daemon cannot hide containers. MariaDB (the panel's
mail and DNS data) and nginx (serves the panel) are never uninstalled (`UNINSTALL_REFUSED`).

## `agent/src/handlers/backups.rs` (`forget_all`)

Forgets every snapshot of the restic repository by id and prunes. Refused while a backup or restore runs.

## `src/lib/serverReset.ts`

Shared types (`ResetPlan` is the agent's body), the reserved database, role and package lists the inventory
hides, and `planFromSelection`, which keeps only ids the server-side inventory offered. A selection naming
anything else (a stale list, or a hand-made request) is refused as a whole.

## `src/server-actions/serverReset.ts`

- `loadServerResetInventoryAction` (admin): reads every category in parallel; a category that cannot be read
  shows its error and offers nothing. SSH keys are listed for root and the human Linux users, authorized keys only; when the
  users or one user's keys cannot be read, the category shows the error.
  A DNS zone that holds the panel hostname is marked.
- `startServerResetAction` (admin): needs the "cannot be undone" acknowledgement, the account password, the TOTP
  code when two-factor is on (a code is single-use, like at login), and the confirm phrase, which is the server's
  hostname (`RESET SERVER` when it cannot be read). Password tries share the login rate limit under the key
  `server-reset:<email>`. The inventory is rebuilt and the selection checked against it before the agent call.
  Every try is audited as `server.reset`; the plan is in the request hash, the target lists counts per category.

## `src/app/(panel)/settings/ServerResetSection.tsx`

Admin-only section, loaded on demand so the Settings page does not read the whole server. Stages: choose (a
box per category with "All n" and a "Pick items" list, "Select everything", Apps' "also delete data" switch,
storage flags) -> review (step 1: summary and acknowledgement) -> confirm (step 2: phrase, password, 2FA) ->
the task log through `TaskProgress`. Styles in `serverReset.module.css`; the footer stays stuck to the bottom of
the screen while choosing, for phones. Its description lives on the section's info icon in `settings/page.tsx` (`SectionTitle`), not in this component.
