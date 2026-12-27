# Deploy

The panel is designed to install onto a fresh Ubuntu 24.04 LTS server and bring up everything (nginx, MariaDB, PowerDNS, Postfix, Dovecot, Rspamd, fail2ban, UFW, restic, Node, Rust toolchain, the panel itself, the agent itself) in one shot.

## Requirements

- Fresh Ubuntu 24.04 LTS (server edition).
- 2 GB RAM minimum (build of the Rust agent and the Next.js standalone bundle is the peak).
- 20 GB disk minimum.
- A public IPv4 address.
- A domain you control. Pick a subdomain for the panel (e.g. `panel.example.com`).

## First install

```bash
ssh root@your-server
git clone https://github.com/Meliorate-agency/vps-panel.git /root/vps-panel-src
bash /root/vps-panel-src/scripts/install.sh --domain panel.example.com --email you@example.com
```

Step by step, including IP-only installs and private forks: [FIRST_INSTALL.md](../FIRST_INSTALL.md). The clone stays at `/root/vps-panel-src`: updates pull into it.

The script will:

1. Update apt and install all packages (see [SECURITY.md](SECURITY.md) for what each is hardened to).
2. Create system users `vps-panel`, `apps`, `vmail`.
3. Install rustup (as root).
4. Install Node 22 LTS from NodeSource (a server that already has Node 20 or newer keeps it).
5. Generate `JWT_SECRET`, `AGENT_TOKEN`, `RESTIC_PASSWORD` and write `/etc/vps-panel/.env`.
6. Initialize MariaDB, create databases `panel`, `pdns`, `mail`, plus their service users.
7. Configure PowerDNS, Postfix, Dovecot, Rspamd to read from MariaDB.
8. Apply hardening (UFW, fail2ban jails, sysctl, unattended-upgrades, chrony). SSH is left permissive on purpose, see [SECURITY.md](SECURITY.md).
9. Build the agent in release mode and, in `/opt/vps-panel/app`, the panel (`npm ci && npm run build` as `vps-panel`), then install both.
10. Install the panel nginx vhost on `panel.example.com` (HTTP first; you will issue HTTPS from the panel UI), enable and start `vps-panel.socket`, `vps-panel-agent.service` and `vps-panel.service`, and check for six seconds that both services stay up.
11. Print the bootstrap admin credentials.

After it exits, point your DNS so `panel.example.com` resolves to the server, open the panel, log in, enroll TOTP, then go to Settings -> Issue cert for panel host.

Run the installer over SSH. In the panel's own terminal it stops before it changes anything, because it restarts the service that terminal runs in.

Running the installer again on an installed server keeps what was set since: the panel hostname, the secrets in `.env`, the database passwords, the SSH settings, the panel vhost, a Postfix smarthost (`relayhost`) and `mynetworks`, and the firewall rules. It opens the web, mail and DNS ports once (`/etc/vps-panel/firewall-set` marks that); on a re-run a port you closed stays closed, a firewall you switched off stays off, and it only makes sure SSH is allowed. Also on a re-run:

- `--domain` must be the hostname the panel has now. Change the hostname in Settings > Panel hostname.
- If the build fails or the new version does not stay up, the panel that was installed is put back.
- It does not run at the same time as an update.
- After an uninstall without `--purge`, the panel's vhost is put back with its certificate, as long as that is valid.

An install without a hostname answers on the server's IP address. It stops when another nginx site is already the `default_server` on port 80.

## Update

Automatic by default: once a day the agent checks for a new version and installs it the same way as the Update button, unless a task is running (it tries again an hour later) or the clone on the server has local commits. It compares with the version that is installed (`/etc/vps-panel/installed-commit`), not with the clone. A new version that did not stay running is not tried again by itself, and one that could not be built is tried three times (`/etc/vps-panel/failed-update`); the Update button always tries. Turn it off, and see the last check, in Settings > Panel > Panel updates.

The Update button in the panel's top bar, or by hand:

```bash
bash /root/vps-panel-src/scripts/update.sh
```

Pulls, builds the agent and the panel, and only then installs them and restarts both services. If a build fails, the previous panel install is restored and nothing else changes. When the agent build fails, Rust is updated (`rustup update stable`) and the build is tried once more. SQLite migrations run on panel start. Before the restart the script waits up to 15 minutes for running tasks (a deploy, a backup). If they are not done by then, it puts the files back, names the tasks and exits with an error: run it again later.

If the new agent or the new panel does not stay up after the restart, or the script is stopped between the build and the restart, the update is rolled back: the previous agent binary, unit files and panel install are put back together, both services are restarted on them, and the script says so and exits non-zero (the update task in the panel is marked failed). Not undone:

- Database migrations. They only add tables and columns, which the previous version ignores.
- What the update changed in the nginx, mail and DNS configuration. Each of those changes is checked when it is made and put back by itself if the check fails.
- The checkout. It stays at the new commit. The panel still offers the update, and running it again tries the same version again.

The previous version stays on the server until the next update: `/opt/vps-panel/app.prev`, `/usr/local/bin/vps-panel-agent.prev` and the unit files in `/var/backups/vps-panel-config/units.prev`.

Use the Update button or SSH, not the panel's own terminal: there the script is ended by the agent restart it performs, and nothing checks the result or rolls it back.

## Uninstall

```bash
bash /root/vps-panel-src/scripts/uninstall.sh
```

Stops both services and `vps-panel.socket`, removes the systemd units, the panel's nginx vhost (a copy stays in `/etc/vps-panel/panel-vhost.saved` for a later install), the agent binary and `/opt/vps-panel`; leaves `/var/lib/vps-panel`, `/etc/vps-panel` and the MariaDB databases alone. `--purge` also removes the panel's own state: `/var/lib/vps-panel` (panel.db, the Files trash), the plain-SQL database dumps in `/var/backups/vps-panel-db-dumps` (their encrypted copies stay in the repository), its logs, `.env`, the agent token, the panel access list and the `panel` database. Certificates, app env files, the backup key and repository, the `pdns` and `mail` databases, site vhosts and app units stay: nginx, your apps, DNS and mail keep running on them. The script lists the certificates still in use with their end dates: nothing renews them any more. The log format in `/etc/nginx/conf.d/vps-panel-privacy.conf` stays while another nginx file uses it.

## Backups

On the Backups page. The restic repository is `/var/backups/vps-panel`, on the same server. When a database dump fails, the backup ends as failed and no older backup is removed.

- **Run backup now** always works. **Automatic backups** are off until you turn them on: every 6 or 12 hours, every day or every week, at a time in the panel's time zone. A server that was down catches up with one backup. An automatic backup waits while another task runs, and a failed one is tried twice more, an hour apart.
- **What is kept**: 7 daily, 4 weekly and 6 monthly backups (with a 6- or 12-hour interval also the newest 4 or 2), or only the newest ones, at least 3.
- **Notifications**: with automatic backups on you hear about a failed one, and about none finishing in time. With them off, nothing is said about the age of the newest backup.
- **Disk space**: a backup does not start with less than 5% of the disk free (at least 1 GiB, at most 2 GiB), and stops when half of that is left. What it had written is removed again.

### A copy outside the server

Optional, off by default: Backups > Copy outside this server. It works with any S3-compatible storage. Create a bucket and a key that may read, write and delete in it, and use one folder per server. After every complete backup the newest one is copied there, encrypted with the same backup password, and the folder keeps as many backups as the server does. A copy that fails is tried again after 10 minutes, 1 hour, 6 hours and then daily. A copy in progress stops when a backup starts and goes on afterwards.

**If the server is lost, you need three things that you kept somewhere else**: the backup password (Backups > Show the backup password), the address, bucket and folder, and a working access key and secret key. On any Linux computer with [restic](https://restic.net) installed:

```bash
export RESTIC_REPOSITORY='s3:https://s3.example.com/my-bucket/my-server'
export RESTIC_PASSWORD='the backup password'
export AWS_ACCESS_KEY_ID='the access key'
export AWS_SECRET_ACCESS_KEY='the secret key'
restic snapshots
restic restore latest --target ./restored
```

The database dumps are then in `restored/var/backups/vps-panel-db-dumps`. If your provider names a region, also set `AWS_DEFAULT_REGION`. Try this once before you need it.

## Manual recovery

If the panel is broken and you need to fix it from SSH:

- Panel logs: `journalctl -u vps-panel.service -f`
- Stop the panel: `systemctl stop vps-panel.socket vps-panel.service`. With only the service stopped, the next request starts it again, because systemd holds port 10000. Start it with `systemctl start vps-panel.socket vps-panel.service`.
- Agent logs: `journalctl -u vps-panel-agent.service -f`
- Panel DB: `sqlite3 /var/lib/vps-panel/panel.db` (`apt install sqlite3` first; the installer does not install the CLI)
- Agent socket health: `curl --unix-socket /run/vps-panel/agent.sock http://x/health -H "Authorization: Bearer $(cat /etc/vps-panel/agent.token)"`
- Reset admin password: `sudo /usr/local/bin/vps-panel-agent admin-reset --email you@example.com` (type the new password, Enter, then Ctrl-D; writes new argon2 hash to `panel.db`).
