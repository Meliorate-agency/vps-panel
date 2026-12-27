# <img src="docs/logo.svg" alt="" width="52" align="top"> Bolt Panel

**A free, self-hosted cPanel alternative for your own Ubuntu VPS.** Deploy Node.js apps from Git, any Docker image, or your own Dockerfile, run your domains, SSL, DNS and email with webmail, and manage databases and backups from one fast panel. Point Claude or any other MCP client at it and let an AI agent do the clicking.

[![License: AGPL-3.0](https://img.shields.io/github/license/Meliorate-agency/vps-panel)](LICENSE)
![Ubuntu 24.04](https://img.shields.io/badge/Ubuntu-24.04_LTS-E95420?logo=ubuntu&logoColor=white)
![Rust agent](https://img.shields.io/badge/agent-Rust-B7410E?logo=rust)
![Next.js UI](https://img.shields.io/badge/UI-Next.js_16-000000?logo=nextdotjs)
[![GitHub stars](https://img.shields.io/github/stars/Meliorate-agency/vps-panel?style=social)](https://github.com/Meliorate-agency/vps-panel/stargazers)

![Bolt Panel dashboard](docs/screenshots/dashboard.png)

## Why Bolt Panel

- **Free and open source.** AGPL-3.0, no per-account licence, no telemetry ([what does leave the server](docs/PRIVACY.md#what-leaves-the-server)).
- **Light.** nginx, a Rust agent and a Next.js UI. No Apache/PHP stack to babysit; a 2 GB VPS is enough.
- **Git or Docker image to running app in one form.** Each app gets its own systemd service, an nginx vhost and a Let's Encrypt cert, with "update available" badges and one-click updates that roll back the build and the checkout if the new version does not come up, with an optional migration command before the restart.
- **Your own mail server, done right.** Postfix, Dovecot and Rspamd with DKIM, SPF and DMARC published for you, Roundcube webmail, forwarders, catch-alls and delivery tracking.
- **AI-ready.** A built-in MCP server exposes 50+ tools to Claude Desktop, Cursor or your own agent, with read-only or full-access tokens and an audit log of every call.
- **Safe by design.** The UI never runs as root: a small Rust agent does privileged work over a Unix socket. The installer hardens the OS (ufw, fail2ban, AppArmor, unattended-upgrades, SSH, sysctl).

## Features

- **Apps:** deploy Node.js apps from Git or a folder, or any public Docker image (Uptime Kuma, Gitea, Metabase...), or build your own repository's Dockerfile in any language, with env, kept folders and memory/CPU limits. Start/stop/restart, update checks with automatic rollback, folders to group them.
- **Domains and DNS:** nginx sites (reverse proxy to a port, static folder, redirects), authoritative DNS with PowerDNS, one-click DNSSEC, IPv6 switched on or off per domain, and an MCP delegation check that tells whether a domain's registry and public DNS already point at this server.
- **SSL:** in-process ACME (Let's Encrypt), automatic renewal.
- **Mail:** virtual mailboxes with quotas, DKIM signing, forwarders and catch-alls, delivery tracking, Roundcube webmail where each person sets their own filters and Out of Office.
- **Databases:** MariaDB and PostgreSQL users, databases and grants, SQL dump import, phpMyAdmin and pgAdmin.
- **One-click installs:** Docker, Redis, Qdrant, n8n, phpMyAdmin, pgAdmin, Roundcube, Tailscale.
- **Operations:** encrypted, deduplicated backups with restic, by hand or on a schedule you choose, with an optional copy to S3 storage outside the server, cron jobs, live logs, a web terminal, task progress, audit log, health charts, and notifications by email, webhook, Telegram or straight to a Human2Human AI agent when something fails: tasks, services, disks, the mail queue, certificates, memory.
- **Security:** firewall and fail2ban bans from the UI, SSH keys and sshd settings, TOTP two-factor login, panel IP allowlist, admin and user roles.
- **My Networks:** link several servers and see their status in one panel.
- **Themes:** nine built-in colour themes or your own, and the panel updates itself from GitHub.

## Screenshots

<table>
  <tr>
    <td><a href="docs/screenshots/apps.png"><img src="docs/screenshots/apps.png" alt="Apps: Git deploys and one-click installs"></a><br><sub><b>Apps</b>: Git deploys, update badges and one-click installs</sub></td>
    <td><a href="docs/screenshots/domains.png"><img src="docs/screenshots/domains.png" alt="Domains: routing, SSL and DNS"></a><br><sub><b>Domains</b>: routing, SSL and DNS in one table</sub></td>
  </tr>
  <tr>
    <td><a href="docs/screenshots/mailboxes.png"><img src="docs/screenshots/mailboxes.png" alt="Mailboxes: quotas, forwarders, delivery tracking"></a><br><sub><b>Mail</b>: mailboxes, forwarders, catch-alls and delivery tracking</sub></td>
    <td><a href="docs/screenshots/mcp.png"><img src="docs/screenshots/mcp.png" alt="MCP server for AI agents"></a><br><sub><b>MCP</b>: connect Claude or any MCP client in one paste</sub></td>
  </tr>
  <tr>
    <td colspan="2"><a href="docs/screenshots/themes.png"><img src="docs/screenshots/themes.png" alt="Themes"></a><br><sub><b>Themes</b>: shown here in Dragon, one of nine presets</sub></td>
  </tr>
</table>

## Bolt Panel or cPanel?

| | Bolt Panel | cPanel |
|---|---|---|
| Price | Free, open source | Paid licence per account |
| Built for | One owner running their own apps, mail and DNS | Hosting many separate customer accounts |
| Stack | nginx, Rust agent, Next.js | Apache, PHP, Exim |
| Deploying apps | Node.js from Git, any Docker image or your own Dockerfile, one form | PHP first; Node via Passenger |
| AI agents | Built-in MCP server | Classic APIs |
| Several servers | One view (My Networks) | One WHM per server |
| PHP / WordPress | Not supported | Yes |
| Resellers, customer accounts | Not supported | Yes |

## Install

On a fresh Ubuntu 24.04 server, as root:

```bash
git clone https://github.com/Meliorate-agency/vps-panel.git /root/vps-panel-src
bash /root/vps-panel-src/scripts/install.sh --domain panel.example.com --email you@example.com
```

The script installs everything, generates secrets, creates system users, brings up the agent and the panel, and prints the bootstrap admin credentials. Leave out `--domain` / `--email` to be asked, or to install in IP-only mode. Step by step: [FIRST_INSTALL.md](FIRST_INSTALL.md). Updates, uninstall and recovery: [docs/DEPLOY.md](docs/DEPLOY.md). Threat model and hardening: [docs/SECURITY.md](docs/SECURITY.md). What personal data the server stores, for how long, and what leaves it: [docs/PRIVACY.md](docs/PRIVACY.md).

## Develop

How the panel and the agent fit together, and the rules the code relies on: [docs/INTERNALS.md](docs/INTERNALS.md).

For local development on a workstation (no system mutations, no privileged paths):

- `npm install`
- `npm run dev`  - panel on `http://localhost:10000`
- `cargo check --manifest-path agent/Cargo.toml` - the agent will only fully build/run on Linux because of UnixListener and `nix` requirements.

## Out of scope

PHP and WordPress hosting, reseller and customer accounts, and managing several servers from one panel: My Networks shows the other servers' status, and each server is still managed in its own panel.

## License

[AGPL-3.0](LICENSE). You may use, change and share it; if you run a modified version as a service for others, you must publish your changes under the same license.

If Bolt Panel saves you a cPanel licence or an afternoon of server setup, a star helps other people find it.
