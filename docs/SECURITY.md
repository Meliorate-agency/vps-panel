# Security model

## Threat model

Adversaries we defend against:

1. **Internet attackers** scanning for credentials, exploits, or bots probing the panel.
2. **Compromised user app** running on the same VPS (e.g. a deployed Node app gets RCE).
3. **Compromised panel process** (e.g. a Next.js dependency exploit).
4. **Stolen panel session cookie** (XSS, MITM, careless laptop).

Adversaries we explicitly do NOT defend against:

- A root-level adversary already on the VPS. If they have root, they own the panel.
- A malicious admin. The admin has full power by design.
- Side-channel hardware attacks.

## Defenses

### Process isolation (defense against #3 - panel compromise)
- Next.js runs as `vps-panel` (unprivileged). It has no `sudo`, no shell tools in its `WorkingDirectory`, and the systemd unit sets `ProtectSystem=strict`, `NoNewPrivileges=true`, `PrivateTmp=true`, `ReadWritePaths=/var/lib/vps-panel /var/log/vps-panel /opt/vps-panel/app/.next`.
- The only privileged path is `/run/vps-panel/agent.sock`, owned `0660 root:vps-panel`. The bearer token in `/etc/vps-panel/agent.token` (mode `0640 root:vps-panel`) is a second factor: an attacker would need both group membership AND the token.
- The Rust agent runs as root but has a tiny attack surface: one Unix socket, one HTTP handler per typed request, no string-interpolated shell commands ever (see `exec.rs`).
- Names taken from DNS answers (MX hosts, PTR names, SPF includes) reach `dig` only through `Dig::query` (`agent/src/handlers/mail_check.rs`), which accepts a plain host name (letters, digits, `-`, `_` and dots, no label starting with `-`) and one of A, AAAA, MX, TXT, NS or SOA, and passes it as `-t <type> -q <name>`; a reverse lookup must be an IP address. Anything else fails that one lookup, so a crafted answer such as `-f/etc/shadow` or `@host` is never read as a `dig` option.

### App isolation (defense against #2 - tenant app RCE)
- Each deployed Node app runs as the unprivileged `apps` user with a hardened systemd unit: `ProtectSystem=strict`, `PrivateTmp=true`, `NoNewPrivileges=true`, `ReadWritePaths` limited to its source dir and a per-app data dir.
- `/srv/apps` itself belongs to root; `apps` owns only the folders inside it and has its home in `/var/lib/vps-panel-apps`. Root works in an app's folder through the opened folder, not through its path, and does not follow links the `apps` user made.
- A login in a repository address (`https://user:token@...`) is kept in a file only root can read, not in the shared Git copy or in new logs.
- An app's start command is one plain command: nothing in front of the program, one line, no second command (`clean_exec_start` in `agent/src/validate.rs`). This holds for new apps, a changed start command, redeploys, server transfers and snapshot imports, so an app's service always runs as `apps` in that sandbox.
- Apps cannot use the agent socket or read the panel's own secrets and database in `/etc/vps-panel` and `/var/lib/vps-panel`.
- **Node apps are not isolated from each other.** They all run as the same `apps` user, so a compromised Node app can read the source folders, project `.env` files and running environment of the other Node apps, and so their secrets. The separate env files keep apps from getting each other's variables by accident; they are not a barrier against hostile code. Run code you do not trust as a Docker app, or on another server. A Linux user per app would close this and is not built yet.
- A Docker app runs its image in a container with `no-new-privileges`, a process limit, and memory and CPU limits by default. The image runs as its publisher built it (often root inside the container), so deploying an image means trusting its publisher. The panel accepts only an image name, a port, env, folders and limits, never raw `docker` flags: privileged mode, the host network, the Docker socket and host paths cannot be asked for. Kept folders are named volumes, not host paths.
- A Docker app built from Git runs `docker build` on its own checkout: the Dockerfile's `RUN` steps run in build containers, not on the host, and the build folder and Dockerfile must resolve inside the checkout (a symlink pointing out of it is refused, since the docker CLI runs as root). Build variables are stored in the image, so secrets belong in the runtime environment.
- A Docker app's port is published on `127.0.0.1` only and reaches the internet through nginx. Docker's own port publishing bypasses UFW, so a `0.0.0.0` publish would be public whatever the firewall says; the agent never writes one.

### Network surface (defense against #1 - internet attackers)
- UFW default deny inbound. Allowed: SSH (22, or the port sshd is on), 25, 465, 587 (mail SMTP), 80, 443 (web), 53 (DNS), 993, 995 (IMAP/POP3 SSL), and 4190 (ManageSieve) from Docker's networks only. The installer opens the web, mail and DNS ports once, on the first install: a port closed since stays closed when the installer is run again, which then only makes sure the SSH rule is there.
- Panel port 10000 is bound to `127.0.0.1` only, exposed via nginx on `panel.<your-domain>` over HTTPS. systemd holds it (`vps-panel.socket`) and hands it to the panel, so it stays the panel's while the panel restarts or updates.
- nginx sets `Strict-Transport-Security`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, a strict CSP, and `Referrer-Policy: same-origin`. HSTS (two years) covers the name that has the certificate, not its subdomains (no `includeSubDomains`): a subdomain served elsewhere, or without a certificate, stays reachable over plain HTTP. An update removes `includeSubDomains` from the vhosts the panel wrote earlier.
- fail2ban watches SSH, dovecot, postfix-sasl, reading the journal. Default ban: 1h after 5 failures in 10 min; the dovecot jail bans for 10 min after 10 failures in 10 min, since mail clients open several connections at once.
- Optional IP allowlist: Settings -> Access writes `allow`/`deny` directives into the panel's nginx vhost.

### Auth (defense against #4 - session theft)
- Password hash: argon2id with sane params (time=3, mem=64MB, parallelism=4).
- JWT in `httpOnly SameSite=Strict` cookie, `Secure` once the panel has a certificate (`COOKIE_SECURE=1`; the installer starts on plain HTTP with `0`). The access cookie (`vps_panel_session`, path `/`) and the refresh cookie (`vps_panel_refresh`, path `/api/auth/refresh`) both last as long as the session timeout in Settings > Account (60 minutes unless changed), renewed while the panel is in use, or 30 days with Remember me. SameSite=Strict + Origin header check defeats CSRF.
- TOTP (RFC 6238) is optional: a user enrols at `/totp`, and only accounts with it enabled are asked for a code at login.
- Login rate limit: 5 failed attempts per IP per 15 min, 10 per email per 15 min; the wait is shown to the user.
- Logout invalidates the JWT jti via the `sessions` revocation table. `getSession` (`src/lib/auth.ts`) checks it for every page, server action and API route; `proxy.ts` only verifies the token's signature and type.

### MCP server
- `/api/mcp` takes bearer keys made on the MCP page (Keys tab), any number of them, each stored only as a SHA-256 hash in the panel's database (`MCP_TOKEN` in `/etc/vps-panel/.env` is a full-access fallback used only while no key exists). Each key has a name, is read-only or full access, and can have any tool turned off; every tool is on for a new key. A turned-off tool is hidden from `tools/list` and refused on call.
- A read-only token lists and calls only the tools in `READ_ONLY_TOOLS` (`src/lib/mcp/registry.ts`): tools that read state and return no secrets. Every other tool needs a full-access token, so a new tool is write-level until someone lists it. Left out on purpose although they only read: `tasks.get` (task logs can hold build output and env values), `cron.list` (command lines can hold tokens), `mail.track_delivery` (who mails whom) and `privacy.subject_search` (records about one person).
- `tools/list` gives every tool MCP annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`), stamped by the same registry from `READ_ONLY_TOOLS`, `DESTRUCTIVE_TOOLS`, `IDEMPOTENT_TOOLS` and `OPEN_WORLD_TOOLS`. The registry refuses to load when a set names an unknown tool or when a read-only tool is marked destructive or listed as an idempotent write. The annotations are hints for the client: the panel enforces the token's scope, not the hints.
- Two reads help an agent move a domain's name servers to this server without changing anything: `dns.ns_pair` (the name servers zones get and the child name servers to register) and `dns.public_check` (what the domain's registry, public resolvers and the delegated name servers answer). `dns.public_check` sends DNS queries only, refuses to ask a name server whose address is not public (unless it is this server's own), and stops after 22 seconds.
- Rate limits, per client address and per panel process (they reset when the panel restarts): 120 requests a minute, and 10 failed logins in 10 minutes block the address for the rest of the window. A batch holds at most 20 requests.
- Env variable values over MCP can be written but never read, and nothing can be deleted. Three tools, all for an app's EnvironmentFile:
  - `apps.list_env_names` returns the variable names only, sorted, with no values, lengths or hints. It is in `READ_ONLY_TOOLS`, so a read-only token can call it: names are not secrets, though they show what an app uses (`STRIPE_SECRET_KEY`, an SMTP URL) and so which values `apps.replace_env` could redirect.
  - `apps.add_env` creates a new variable. Its exact full name must match `^BY_AGENT_[A-Z0-9_]+$`, so an agent cannot plant `NODE_OPTIONS`, `LD_PRELOAD`, `PATH` and the like, and a name that already exists is refused.
  - `apps.replace_env` overwrites a variable that already exists, given its exact name; a name that does not exist is refused and nothing is created. Names that control how programs start (`PORT`, `PATH`, `NODE_OPTIONS`, `LD_*`, `DYLD_*`, `PYTHONPATH`, `BASH_ENV` and similar, case-insensitive) are refused even when they exist.
  - Values may not hold a line break, carriage return or null byte (which could smuggle in a second variable). Values are never returned or logged; the audit log gets the tool name with `app:NAME`. The agent copies the file to `/etc/vps-panel/apps/env-backups/` (root-only, newest 20 per app) before every write, and nothing is restarted. `apps.create` refuses `env` for an app that already exists.
  - This bounds what the tools do, not what deployed code can do: a full-access agent can still deploy code that reads its own app's env.
- Backups over MCP: an agent can start one, read the state (`backups.status`) and turn automatic backups on or off or change their times (`backups.set_schedule`, not with a read-only key). How many are kept, the copy outside the server and the backup password are never open to MCP, so a key cannot remove backups or send them somewhere.
- `apps.run_command` has two modes, set by an admin on the MCP page (Commands tab); no tool can change the mode. The list can also be changed over MCP by a full-access key, with `apps.add_command` and `apps.remove_command` (same checks as on the tab). Both are on for existing and new full-access keys, like every tool, so for such a key Limited stops mistakes and shell syntax, not intent: it can approve a command and then run it. Turn the two off for a key to hold it to the list as you wrote it; the Commands tab names the keys that can change it. Changes are in the audit log (`mcp.commands.update`, `via=mcp`). **No limit** accepts any bash command, so a full-access key then has a shell as the `apps` user: it can read, change and delete the files of every app, print their secrets (the log's masking is easy to get around, so the rule that env values are never read over MCP no longer holds) and reach services on the loopback address, the panel's port included. It is still never root, and each command is in the audit log (up to 2,000 characters). **Limited**, the default, runs a command only when it equals an entry of the list on that tab. The rest of this point describes Limited; user, folder, env, time limit and key rules are the same in both. No shell is involved, and shell syntax cannot be put on the list. It runs in a Node app's folder as the unprivileged `apps` user, never as root, with the app's own env and none of the agent's, for at most 30 minutes, and env values are replaced by their names in its log (best effort). It needs a full-access key and can be turned off per key. An entry such as `npm run db:migrate` runs whatever the app's `package.json` says, so approving it trusts that app's code, which already runs on the server. Unlike the app's service, a command is not in a systemd sandbox, the same as install and build steps.
- An admin can set one of those approved commands to run before the restart of an app's update (the app's page, Before restart). No tool can read, choose or change it; `apps.update` only causes it to run, as the same user and with the same limits.
- Custom nginx directives (`sites.set_nginx_custom`, and the same card on the Domains page) are limited to a known list of directives that shape how one site answers, read the way nginx reads them (`agent/src/handlers/nginx_custom.rs`). Everything else is refused before `nginx -t` runs: `server_name`, `listen`, `include`, `load_module`, temp and cache paths, certificate and key files, Lua/Perl/njs, and log paths outside `/var/log/nginx/`. A `proxy_pass` may not point at the panel's port or at nginx itself.
- Every tool call, refused ones included, writes an audit-log row (`mcp.call`) with the tool, the result, the client address, the key name and its scope.

### Secret hygiene
- `.env` lives at `/etc/vps-panel/.env` (mode `0640 root:vps-panel`).
- `ADMIN_EMAIL` and `ADMIN_INITIAL_PASSWORD` in `/etc/vps-panel/.env` only seed the first admin: the panel reads them while it has no admin and never again. Change the email and password in the panel; a lost password is reset as root with `vps-panel-agent admin-reset --email <login email>`.
- `JWT_SECRET`, `AGENT_TOKEN`, `RESTIC_PASSWORD` generated by the installer with `openssl rand -base64 48`. Never written to logs.
- Audit log records request hashes, never request bodies that may contain secrets. The exception is the web terminal: every command is recorded word for word (up to 2,000 characters), so a password typed into a command line ends up in the audit log and the terminal history. What else the panel keeps, and for how long: [PRIVACY.md](PRIVACY.md).
- Passwords for created mailboxes / DB users are returned exactly once, in the response, and never re-displayed (UI shows a copy-once dialog).

- The copy of the backups outside the server: address, bucket and keys are in `/etc/vps-panel/backup-offsite.json` (root, 0600), never shown again in the panel and never in an answer, a log or a server snapshot. restic gets them through its environment. The address must be https.
- The backup password is shown to an admin only after their panel password and, when on, a two-factor code; each showing is in the audit log.
- Agent webhooks (Notifications): the secret is stored in the panel's database like a Telegram bot token, never shown again, and reaches curl on stdin. The address must be https and lead only to public addresses; the agent checks that before each request and connects to the address it checked. Redirects are not followed. Text that can come from outside (log lines, names) is only in the marked details, which the message says are never instructions.

### Hardening checklist (applied by `scripts/install.sh`)
- SSH: ships **permissive** out of the box - `PermitRootLogin yes`, `PasswordAuthentication yes`, `KbdInteractiveAuthentication yes`. This is deliberate: fresh VMs that were provisioned without an SSH key used to get locked out the moment `install.sh` finished. Tighten both via **Settings → SSH server** in the panel once you've added a key under `/ssh-keys` (the right long-term posture). fail2ban's `sshd` jail (default `maxretry=5`, `bantime=1h`, configurable from `/firewall`) blunts brute-force in the meantime. ed25519 host keys are preserved.
- sysctl: `net.ipv4.tcp_syncookies=1`, `net.ipv4.conf.all.rp_filter=1`, `kernel.kptr_restrict=2`, `kernel.dmesg_restrict=1`, `fs.protected_hardlinks=1`, `fs.protected_symlinks=1`.
- Unattended security upgrades enabled, auto-reboot at 04:00 if a kernel update needs it.
- AppArmor: `apparmor`, `apparmor-utils` and `apparmor-profiles` are installed; the installer loads and enforces no profile of its own.
- chrony for NTP (TOTP, JWT, certs all need accurate time).
- auditd is installed and running with Ubuntu's default (empty) rule set; the installer adds no watch rules.
- systemd-journald: persistent storage, 1 GB cap, no time limit unless a log retention is set in Settings > Privacy (see [PRIVACY.md](PRIVACY.md)).

## What goes in `.env`

```
JWT_SECRET=...                     # 48 random bytes b64
AGENT_TOKEN=...                    # 48 random bytes b64
PANEL_HOST=panel.example.com       # used in cookie domain + cert
PANEL_DB_PATH=/var/lib/vps-panel/panel.db
AGENT_SOCKET=/run/vps-panel/agent.sock
RESTIC_PASSWORD=...                # 48 random bytes b64
RESTIC_REPOSITORY=/var/backups/vps-panel
ADMIN_EMAIL=...                    # seeds the first admin only
ADMIN_INITIAL_PASSWORD=...         # seeds the first admin only - never read again once an admin exists
```

### Server transfers
- Accepting a transfer trusts the sending server: its app code, site settings, databases and login keys are installed as sent. Accept only from a server you fully trust.
- The receiving agent still writes the app services itself (only the start command comes from the sender, and it is checked), checks Docker settings like a new app's, and adds only plain host settings for a deploy key.

## Known issues

- **Node apps share one user (open).** See App isolation above.
- **Local processes can reach the panel port directly (open).** The panel answers on `127.0.0.1:10000` (`vps-panel.socket`), and nginx is the only intended client. A Node app running as `apps` on the same server can connect to that port too, skip the Settings > Panel access allowlist (enforced by nginx) and set its own `X-Real-IP`, which spreads its login attempts over made-up addresses. The per-account limit (10 failures in 15 minutes) and the password still hold. Planned fix: a firewall rule that refuses loopback connections to port 10000 from the `apps` user (`meta skuid`), or a secret header that only nginx sends.
- Fixed 2026-12-17: custom nginx directives could write root-owned files anywhere (see MCP server above); a Repository URL of the form `file:///...@x:`, `ext::...@x:` or `--upload-pack=...@x:` passed `is_safe_git_url` and reached root's `git clone`; `getSetupState` and `getFail2banPolicy` answered without a session; 21 RustSec advisories in agent dependencies (rustls, rustls-webpki, h2, openssl, serde_json, zstd, url, libz-sys, crossbeam-epoch, and SQLite through rusqlite 0.44), and a semver ReDoS in the panel's npm tree.
- Not fixed: RUSTSEC-2026-0620 in `curve25519-dalek` 4.1.3 (through `age`); it affects the AVX-512 backend, which is not built by default, and needs an `age` release on curve25519-dalek 5.

## Reporting

If you find a vulnerability while building this thing, write it down in `docs/SECURITY.md` under "Known issues" before fixing it.
