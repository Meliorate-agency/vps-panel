# Panel lib reference, part 2

This is the per-file reference for 36 panel source files: `src/lib/mcpToken.ts`, the My Networks modules under `src/lib/networks/`, the remaining `src/lib/` helpers from `notificationEvents.ts` to `useFormActionState.ts`, `src/proxy.ts`, and three files under `src/server-actions/`. It holds what the source comments used to say (purpose, reasons, invariants, contracts with other files and the agent, exact values, failure modes), anchored to files and symbols. `docs/INTERNALS.md` is the overview; read it first for how these pieces fit together.

## `src/lib/mcpCommands.ts`

The commands AI agents may run with `apps.run_command`: one list for every Node app, as a JSON array in the settings key `mcp.commands`.

- No saved value means `DEFAULT_COMMANDS`; a saved empty list means nothing is allowed. An unreadable value also allows nothing, never the defaults.
- `checkCommand` returns what is wrong with a command, or null. It mirrors `parse_command` in `agent/src/handlers/app_command.rs`: change both together. Entries that no longer pass are left out when the list is read.
- `commandsLimited` / `setCommandsLimited`: the mode, settings key `mcp.commands_limit`. Only the exact value `off` means no limit; a missing or unknown value is limited.
- `addCommand` / `removeCommand`: the one place that checks and saves a change, used by the Commands tab's actions and by `apps.add_command` / `apps.remove_command`. `changed: false` means the list was already so. `commandInUse` refuses to take away a command an app runs before its restart.
- `allowedCommand` is what `apps.run_command` calls: `approvedCommand` while limited, else the command as given with `shell: true`. The list also decides which commands an app may run before its restart, in both modes.
- `approvedCommand` is the gate while limited: the requested command, with repeated spaces collapsed, must equal an entry. No prefixes, wildcards or extra arguments. Its error lists what is approved, so an agent can correct itself.
- `appsRunningBeforeRestart`: the apps that run this command before the restart of an update (`apps.pre_restart_command`).

## `src/lib/mcpToken.ts`

The bearer keys external AI clients send to `/api/mcp`. There can be many, each with a name, an access level and a list of tools turned off for it.

- Keys live in the `mcp_keys` table (`src/lib/db.ts`): `name`, `token_hash` (SHA-256 hex, unique), `hint` (last four characters), `scope` (`read` or `full`), `disabled_tools` (JSON array of tool names), `created_at` and `last_used_at` (ISO). The token itself is shown once, when it is made.
- Turned-off tools are stored as a deny list, so every tool is on for a new key and a tool added to the panel later is on for existing full-access keys. Read-only keys still never get a write tool: the scope check comes first (`toolAllowed`).
- History: a single token used to sit in settings, first in plaintext (`mcp.token`), later as a hash with scope, hint and creation time (`mcp.token_hash`, `mcp.token_scope`, `mcp.token_hint`, `mcp.token_created`). `migrateSingleToken` turns either into a key named "Default key" with the same hash (plaintext ones get scope `full`) and blanks those settings, in one transaction, so connected clients keep working. It runs from `listMcpKeys` and `createMcpKey`.
- `MCP_TOKEN` in `/etc/vps-panel/.env` (`config.mcpToken`) still works as a full-access fallback with every tool, but only while no key exists.

### `McpScope`

`"read" | "full"`. `"read"` allows only the tools that read state without exposing secrets (`READ_ONLY_TOOLS`); `"full"` allows every tool not turned off for the key.

### `McpTokenInfo` / `getMcpTokenInfo`

Whether MCP is on: `source` `"db"` (at least one key) or `"env"` (the fallback), `scope` `"full"` when any key has full access, and the number of keys. Null when MCP is off. Used by the sidebar badge, `/ai-agent` and the network stats (`ownMcp`).

### `verifyMcpToken`

Returns the caller (key id, name, scope, set of turned-off tools) for a presented token, or null. The token is hashed, looked up by hash, and the stored hash compared again with `timingSafeEqual`. A match stamps `last_used_at`. With no keys, the presented token is compared with the hash of `MCP_TOKEN`; the env caller is named `MCP_TOKEN (.env)` with full scope and nothing turned off.

### `toolAllowed`

False for a write tool on a read-only key, and for a tool in the key's turned-off set. The route uses it for both `tools/list` and `tools/call`.

### `createMcpKey` / `regenerateMcpKey` / `updateMcpKey` / `deleteMcpKey`

Create returns the new id and the token (32 random bytes as hex). Regenerate replaces one key's token, resets its creation time and clears `last_used_at`; name, scope and turned-off tools stay. Update changes any of name, scope and turned-off tools. Validation (names, duplicates, unknown tools) is in the server actions. `MAX_KEY_NAME` is 60 and `MAX_KEYS` 50.

## `src/lib/mcpToken.ts`

The bearer token external AI clients send to `/api/mcp`.

- Only the token's SHA-256 is stored (settings key `mcp.token_hash`), together with its scope (`mcp.token_scope`), its last four characters (`mcp.token_hint`) and its creation time (`mcp.token_created`). The token itself is shown once, when it is generated.
- History: the token used to sit in `panel.db` in plaintext (settings key `mcp.token`, `LEGACY_KEY`) and always gave every tool. A token from those versions is moved to hash storage on first use with scope `"full"`, so connected clients keep working (`migrateLegacyPlaintext`, called from `getMcpTokenInfo`; it writes hash, scope `full`, hint, then blanks the plaintext key).
- `MCP_TOKEN` in `/etc/vps-panel/.env` (`config.mcpToken`) still works as a legacy fallback with full scope when no token was generated in the panel.

### `McpScope`

`"read" | "full"`. `"read"` allows only the tools that read state without exposing secrets; `"full"` allows every tool.

### `McpTokenInfo`

`source` is `"db"` (generated in the panel) or `"env"` (the `MCP_TOKEN` fallback). `hint` is the last four characters, there to tell tokens apart. `createdAt` is null for the env token or when unknown.

### `getMcpTokenInfo`

Runs the legacy migration, then returns the db token's info when a hash is stored (scope anything other than `"read"` reads as `"full"`), else the env token with scope `full` and `createdAt: null`, else null (MCP is off).

### `verifyMcpToken`

Returns the scope a presented token grants, or null when it is not the token. Both sides are compared as SHA-256 digests with `timingSafeEqual` (the stored hex hash for a db token, the hash of `config.mcpToken` for the env one); a length mismatch returns null before the comparison.

### `regenerateMcpToken`

Replaces the token: 32 random bytes as hex. Returns it in plaintext, the only time it is known. Writes hash, scope, hint, creation time (ISO) and blanks the legacy key.

### `setMcpTokenScope`

Changes only the stored scope.

### `clearMcpToken`

Blanks hash, hint, creation time and the legacy key (not the scope). After this the env fallback (if any) applies, else MCP is off.

## `src/lib/networks/dns.ts`

Name lookups for other servers' addresses, at most one per name at a time.

Why: Node resolves names with `getaddrinfo` on libuv's small thread pool (4 threads), the same pool that gzips the panel's pages, hashes passwords and reads files. A lookup cannot be cancelled: a timed-out fetch leaves its lookup holding a thread until the resolver gives up. When a member's DNS stopped answering (its domain's name servers down), every 10 s ping started one more such lookup, they piled up, and the pool ran out: pings to the healthy members timed out too and the panel stalled. Here a caller joins the lookup already running for that name instead of starting another, and stops waiting at its own deadline. A name whose DNS hangs costs one thread, never more.

The file deliberately has no `server-only` import: it is plain Node, so it can be tried outside Next.

### `Lookup`

The lookup function type (`(host, { all: true }) => Promise<LookupAddress[]>`); injectable so tests can replace `dns.promises.lookup`.

### `DnsError`

The name did not resolve, or not before the caller's deadline. Messages: `DNS_TIMEOUT_MESSAGE` = "its name did not resolve in time (no DNS answer: are its domain's name servers down?)" (the caller's signal aborted), `DNS_FAILED_MESSAGE` = "its name does not resolve (DNS)" (the lookup failed or returned no addresses).

### `HostResolver`

- `resolve(host, signal)`: the addresses `host` resolves to. An IP address is returned as it is (brackets stripped, lower-cased, with its family), without a lookup.
- `inFlight()`: the number of lookups still running, by name.

### `createHostResolver`

Keeps a `pending` map name -> running lookup promise. A new lookup removes itself from the map when it settles (only if the map still holds that same promise). It gets a no-op `.catch` because every caller may have stopped waiting by the time it fails (avoids an unhandled rejection). Each caller waits through `untilAborted`.

### `untilAborted`

Wraps the shared lookup for one caller: rejects with the timeout `DnsError` when the caller's signal aborts (immediately if already aborted), resolves with the addresses when there are any, and rejects with the failed `DnsError` on an empty answer or a lookup error. Removes its abort listener once settled.

### `peerHosts`

The one resolver for the heartbeat loop, the peer routes and the page. Kept on `globalThis.__vpsnetHosts` because they can be separate module instances and they must share the running lookups.

## `src/lib/networks/geo.ts`

Where a server is, from the IP its address resolves to (shown on the My Networks page).

### `ServerLocation`

- `label`: for example "Falkenstein, Germany" (city and country).
- `detail`: hover text: region, network operator and the IP looked up, joined with " · ".

### Cache constants and state

- `FOUND_TTL_MS` = 24 h: servers rarely move, so a found location is kept for a day.
- `FAILED_TTL_MS` = 10 min: a failed lookup (service down, rate limited, no DNS) is retried after this.
- `TIMEOUT_MS` = 5 s for both the DNS resolution and each HTTP request.
- The cache (`Map` host -> `{ at, loc }`) and the set of pending hosts live on `globalThis.__networksGeo` so dev-mode module reloads keep the cache.

### `serverLocations`

The location of each server URL as known now (a missing entry or null = not known, or a private address). Unknown and stale hosts are looked up in the background so the page never waits on DNS or the geolocation service; the networks page re-renders every 10 s and picks them up. A host already pending is not looked up twice. A failed refresh keeps the location found before (`loc ?? e?.loc`).

With the lookups switched off (Settings > Privacy > Outside lookups, `serverGeoEnabled()` false) nothing is looked up and nothing is shown, a location found earlier included: the returned map is empty.

### `locate`

Resolves a name if needed, returns null for private addresses, then asks ipinfo.io and falls back to GeoJS.

### `resolve`

Prefers the IPv4 address, else the first one. Goes through the heartbeat's shared resolver (`peerHosts()` from `dns.ts`), so a member whose DNS hangs holds one lookup, not two.

### `isPrivate`

Addresses no public geolocation knows: loopback, LAN, CGNAT (Tailscale). IPv4: `10/8`, `127/8`, `0/8`, `169.254/16`, `172.16/12`, `192.168/16`, `100.64/10`. IPv6: `::1`, `fc`/`fd` prefixes (ULA), `fe80:`.

### `getJson`

Re-checks `serverGeoEnabled()` before every request: switched off while a lookup was under way, its next request stays here (returns null). `cache: "no-store"`, `Accept: application/json`, 5 s timeout; a non-2xx answer is null.

### `build` and `countryName`

`build` returns null when neither city nor country is known; the detail's place line leaves out the region when it equals the city. `countryName` turns an ISO country code into an English name with `Intl.DisplayNames`, falling back to the code.

### `fromIpinfo`

`https://ipinfo.io/<ip>/json`; no API key is needed for this volume (a handful of hosts a day). An answer flagged `bogon` is null.

### `fromGeojs`

`https://get.geojs.io/v1/ip/geo/<ip>.json`, used if ipinfo.io is down or rate limits this server. Uses `country_code` (else `country`) and `organization_name`.

## `src/lib/networks/heartbeat.ts`

The My Networks heartbeat loop.

### `startHeartbeat`

Every 10 s (`HEARTBEAT_MS`): ping every member of every network this server is in, then send the offline / back online alerts (Notifications). Started once per panel process, from `src/instrumentation.ts`; the interval handle lives on `globalThis.__vpsnetHeartbeat` so a second call does nothing, and it is `unref`'d. A slow round (every ping waits up to 5 s) skips a beat (the `busy` flag), never stacks. Every sixth beat (`beats++ % 6 === 0`, so the first one and then once a minute) also checks this server's own address (`readdress`).

### `tick`

Does nothing without networks. Optionally runs `readdress` for every network, reads `ownStats()` once, pings every member except this server in parallel, then runs `checkAlerts`.

### `ping`

POSTs `/api/peer/heartbeat` to the member with `{ network, rosterVersion, name, stats }` and a 5 s timeout, and records the outcome (`recordOutbound`: rtt, the name and stats it reported, or the error).

- If the answer carries a `roster`, the member holds a newer member list than this server: `takeRoster` applies it.
- If this server owns the network and the answer's `rosterVersion` is lower than the owner's, the member missed a change (it could not reach the owner): the owner hands the list over with `pushRoster` to that member alone.
- Errors only matter further when they are a `PeerError` from the network's owner:
  - 403 with a `removed` notice that `applyRemoval` accepts: the owner removed this server while it could not be told. The network is dropped and audited as `networks.removed` (`via=heartbeat to <url>`).
  - 404 carrying a `roster`: the owner deleted the network while this server could not be told; its 404 carries the last member list, handed to `takeDissolved`. Without it this server kept the network, showed every member offline and sent the alerts.

### `readdress`

Handles the panel's host name changing since this server joined (Settings > Panel hostname): the others still ping the old address. Only acts when this server's own member entry has a URL different from `ownUrl()`. It first checks that the new address answers with this server's key (`fetchIdentity`); only then:

- the owner updates its own entry (`upsertMember`), publishes a new roster and pushes it to every other member;
- a member asks the owner to update it: a join (`/api/peer/join`, 25 s timeout) with its key and no code, which the owner checks the same way, and takes the roster the owner returns.

Success is audited as `networks.readdress` ("this server's address <old> -> <new>"). A failure is only a console warning ("address change ... not taken yet"); it is retried on a later address check.

### `checkAlerts`

For every member other than this server, a member is down when `now - max(lastSeen, member joined_at, myJoin, startedAt) >= OFFLINE_MS` (60 s). `startedAt` is `panelStartedAt()` from the store, stamped once per process on `globalThis`, so the page's status and the alerts share one start time.

- `myJoin` is when this server joined: the roster gives each member the time IT joined, days ago for the old ones, so a server that had just joined used to report them offline before its first ping had a chance.
- `startedAt` and `joined_at` are in the max because nobody had a chance to ping in the first minute after a restart or after joining.

When down and not yet alerted, it stamps `alerted_at` and sends `network.peer_down` ("<name> is offline", body with the URL, the network, "has not answered <self> for over a minute", the last seen time or "It has not answered since it joined.", and the last error). When no longer down, alerted, and seen within `ONLINE_MS` (30 s), it clears `alerted_at` and sends `network.peer_up` with the approximate outage length in minutes (`(now - alerted_at + OFFLINE_MS)` rounded, at least 1, since the alert went out one minute after the last contact). The member's name is its live name, else its roster name.

### `alert`

Sends the notification through the agent (`agent.notifications.send`); a failure is only logged.

## `src/lib/networks/identity.ts`

This server's identity in My Networks.

### `Identity`, `nodeIdentity`

An Ed25519 key made on first use and kept next to `panel.db` (`node-identity.key`, mode `0600`, only the panel user reads it), as a PKCS#8 PEM. Other servers pin the public half when this one joins; a new key means leaving and joining every network again. `publicKey` is the raw 32-byte key as base64url (the JWK `x`), `fingerprint` its SHA256 fingerprint, `sign` an Ed25519 signature as base64url. Cached in the module after the first call.

The file is created with flag `wx`: when two requests race to create it, the first file wins and the loser (`EEXIST`) reads that file instead. Any read error other than `ENOENT` is thrown.

### `ownName`

How this server shows up in networks: the name set on the page (setting `networks.node_name`), else the panel host name (`config.panelHost`), else `os.hostname()`.

### `ownUrl`

The address other servers use for this one: `https://` and the panel's host name. `NETWORK_PUBLIC_URL` in `/etc/vps-panel/.env` overrides it, for a panel that other servers reach through another name or port. Without a host name, or when the host is an IPv4 address (digits and dots) or contains `:` (IPv6), it returns a `problem`: "This server has no panel hostname yet (it is reached by IP). Servers reach each other over HTTPS by name: set one under Settings > Panel hostname and let it issue the certificate." A value `normalizePeerUrl` rejects is returned as the problem text.

## `src/lib/networks/peer.ts`

Signed HTTP between servers: the outbound client (`peerRequest`, `fetchIdentity`) and the inbound checks for the `/api/peer/*` routes (`readSignedRequest`, `signedJson`, rate limits, replay protection). Outgoing requests use the user agent `vps-panel-network/1`.

### `PeerError`

A request to another server failed. `status` 0 means it was never answered (DNS, connect, TLS, timeout); otherwise the HTTP status. `body` is the parsed JSON error body, when there was one (the heartbeat reads `removed`, `roster` and `sig` from it).

### Outbound: `peerRequest`

POSTs a signed request to another server and checks its signed answer. `to` is the recipient's public key: only that server can answer (it is part of the signed message, and the answer must be signed by it). Steps: sign `requestMessage` (method `POST`, path, recipient key, millisecond timestamp, 16-byte nonce, SHA-256 of the body); resolve the name first (`resolvesFirst`); fetch with `redirect: "manual"`, `cache: "no-store"` and the caller's timeout; read the body capped at `MAX_BODY`. A non-2xx answer throws `PeerError` with `describeStatus`. A 2xx answer whose `x-vpsnet-key` is not `to`, or whose signature over `responseMessage(nonce, ts, sha256(body))` fails, throws "the answer is not signed by that server's key (does another server answer at its address now?)". An unparseable body throws "unreadable answer". Returns the JSON and the round-trip time in ms.

### Outbound: `fetchIdentity`

Asks the server at `url` for its key, signed over a fresh 24-byte challenge (`GET /api/peer/identity?c=<challenge>`, default timeout 8 s). The answer must carry a valid `key` and a signature over `identityMessage(challenge)`, else "its answer is not a vps-panel server identity".

### Outbound: `resolvesFirst`

Looks the server's name up through the shared resolver (`dns.ts`) before fetch does: a name whose DNS hangs then costs one lookup in all, instead of one more stuck lookup per ping. fetch resolves the name again, which is quick for a name that has just answered (systemd-resolved caches it). An unparseable URL returns without a lookup: fetch then reports the bad address.

### Outbound: `readCapped`

Refuses an answer larger than `MAX_BODY` (64 KiB): first by its `content-length`, then while streaming, cancelling the body and throwing "the answer is too large".

### Outbound: `describeStatus`

Turns an HTTP failure into an operator sentence: a 3xx is "the address redirects to <location, first 120 chars>; use the address it ends up at"; a `clock skew` error with the peer's `now` gives the offset in seconds and "turn on time sync on both (timedatectl set-ntp true)"; any other JSON `error` (first 240 chars) is shown as is; a bare 403 is "HTTP 403 before its panel (its Settings > Panel access, or its panel needs the update that adds My Networks)"; 404 is "no My Networks there (its panel needs updating?)"; 502/503/504 is "its panel is not running".

### Outbound: `describeFetchError`

`DnsError` keeps its message; `TimeoutError`/`AbortError` is "no answer in time"; then by `cause.code`: `ENOTFOUND`/`EAI_AGAIN` DNS, `ECONNREFUSED` "nothing listens on port 443?", `ECONNRESET`, `UND_ERR_SOCKET` "closed without an answer", `UND_ERR_CONNECT_TIMEOUT`/`ETIMEDOUT` "connecting timed out (a firewall?)", `EHOSTUNREACH`/`ENETUNREACH`, and any code matching `CERT|SSL|TLS|SELF_SIGNED|UNABLE_TO_VERIFY` "its HTTPS certificate is not valid (...)".

### Inbound: `clientIp`

nginx sets `X-Real-IP`, and the panel only listens on 127.0.0.1, so the header is trusted; falls back to the first `X-Forwarded-For` entry, then "unknown".

### Inbound: `readSignedRequest`

Reads and checks a request from another server: size, rate, signature (made for this server's key, over this method, path and body), clock and nonce. Returns the sender's key, the nonce and the parsed body, or the error response. Order:

1. An address with too many recent failures (`blocked`) gets 429 "too many bad requests from this address; try again in a few minutes".
2. Per path and IP, more than `perMinute` requests in 60 s gets 429.
3. A body over `MAX_BODY` (by header, then by actual size) gets 413.
4. Missing or malformed key, timestamp (12 to 15 digits) or nonce: 400 "not a signed request", counted as a failure.
5. A timestamp more than `MAX_SKEW_MS` off: 401 "clock skew" with this server's `now` (the sender turns it into the offset message).
6. A bad signature: 401 "bad signature (not meant for this server, or changed on the way)", counted as a failure.
7. A key+nonce pair already seen: 401 "replayed request".
8. A body that is not a JSON object: 400.

### Inbound: `signedJson`

A 200 JSON answer (`cache-control: no-store`) signed for the request with `requestNonce`: headers carry this server's key, a timestamp and the signature over `responseMessage(requestNonce, ts, sha256(text))`.

### Inbound: `peerError`

A JSON `{ error, ...extra }` error response with `cache-control: no-store`.

### Rate limits and nonces (`guard`, `count`, `overLimit`, `noteFailure`, `blocked`, `replayed`)

Rate limit windows and seen nonces are per panel process, on `globalThis.__vpsnetGuard`, because the route handlers can be separate module instances.

- `count` keeps fixed windows per key; when the map exceeds 10,000 entries, windows older than `FAILURE_WINDOW_MS` are dropped.
- `overLimit(bucket, ip, max, windowMs)` counts one request and says whether it is over `max`.
- `noteFailure` records a bad signature or join code; `MAX_FAILURES` = 30 of them within `FAILURE_WINDOW_MS` = 10 min lock the address out (`blocked`).
- `replayed` remembers `key:nonce` pairs; past 5,000 entries it drops those older than `3 * MAX_SKEW_MS`, which is safe because a request is only accepted within `MAX_SKEW_MS` of its timestamp.

## `src/lib/networks/protocol.ts`

My Networks wire format. Pure functions only (no database, no network), so the peer API routes, the heartbeat loop and the page all agree on it.

Model: every server has an Ed25519 key (`identity.ts`). A request from one server to another carries the sender's public key, a timestamp, a nonce and a signature over those plus the method, the path, the recipient's key and a hash of the body: it cannot be forged, altered, replayed or sent on to another server. Answers are signed by the recipient the same way. The member list (roster) is signed by the network's owner, and a server only takes a roster signed by the owner key it pinned when it joined, so any member can pass the latest one on.

### Constants

- `HEARTBEAT_MS` = 10,000.
- `ONLINE_MS` = 30,000: seen within this, the member is online.
- `OFFLINE_MS` = 60,000: not seen for this long, it is offline and the alert goes out.
- `MAX_SKEW_MS` = 60,000: how far apart two servers' clocks may be.
- `INVITE_TTL_MS` = 1 h: lifetime of a join code.
- `MAX_BODY` = 64 KiB: largest request or answer between servers. nginx caps `/api/peer/` too.
- Headers: `x-vpsnet-key`, `x-vpsnet-ts`, `x-vpsnet-nonce`, `x-vpsnet-sig`.
- Join codes start with `vpsnet1.` (`INVITE_PREFIX`).

### Encodings and validators

`b64url`, `randomToken` (default 16 bytes), `sha256` (base64url digest). The regexes fix the base64url lengths: `KEY_RE` 43 chars = 32 bytes (public key), `ID_RE` 22 chars = 16 bytes (network and invite ids), `SECRET_RE` 43 chars = 32 bytes (invite secret), `NONCE_RE` 16 to 64 chars, `SIG_RE` 86 chars = 64 bytes (Ed25519 signature). `isKey`, `isId`, `isSecret`, `isNonce`, `isSig` are the type guards.

### `fingerprint`

What operators compare by eye, in the form `ssh-keygen -l` prints: `SHA256:` plus the unpadded standard base64 SHA-256 of the raw key bytes.

### `publicKeyObject`, `verifySig`

Builds an Ed25519 `KeyObject` from the base64url key (via JWK) and caches it (the cache is cleared past 1,000 keys). `verifySig` returns false for a malformed signature or any verify error.

### Signed messages

Each kind starts with its own tag, so a signature made for one kind can never pass as another (important because the identity endpoint signs any challenge it is sent). Lines are joined with `\n`:

- `requestMessage`: `vpsnet1-req`, method, path, recipient key, timestamp, nonce, body hash.
- `responseMessage`: `vpsnet1-res`, the request's nonce, timestamp, body hash.
- `identityMessage`: `vpsnet1-id`, challenge.
- `rosterMessage`: `vpsnet1-roster` then the roster JSON.
- `removalMessage`: `vpsnet1-removed`, network id, the removed key, version. It is the owner's answer to a server it removed: that one key, no member list.

### `normalizePeerUrl`

A member's address: https, a DNS name (an IP address has no certificate, and nothing local), no path. Returns the origin. Rejects credentials, any path other than `/`, a query or a fragment ("the address is https:// and the host name, with nothing after it"), and a host that is not a dotted DNS name with an alphabetic TLD or ends in `.localhost` ("... is not a public DNS name (servers reach each other over HTTPS by name)").

### `cleanName`, `nameOrNull`

Trims and collapses whitespace; required; at most 64 characters; no control characters (`\x00` to `\x1f`, `\x7f`), `<` or `>`. The regex literally contains control characters, which is why it carries an `eslint-disable-next-line no-control-regex` directive. `nameOrNull` returns null instead of throwing.

### `Invite`, `encodeInvite`, `decodeInvite`

An invite carries the network id and name, `url` (the owner's address), `owner` (the owner's public key, pinned by the server that joins), the invite `id`, the `secret` and `expires`. Encoded as `vpsnet1.` plus base64url JSON with short keys (`v: 1, n, nm, u, k, i, s, e`). Decoding strips all whitespace (a code wrapped over lines still works) and gives operator messages: "not a join code (join codes start with vpsnet1.)", "the join code is incomplete; copy all of it again" (bad base64/JSON or a missing/invalid field), "the join code is from a newer panel; update this panel first" (`v !== 1`).

### `Roster`, `parseRoster`

`dissolved` true means the owner deleted the network: every member drops it. `parseRoster` takes the JSON string (at most `MAX_BODY`), requires `v: 1`, a valid network id and owner key, a safe-integer `version`, a boolean `dissolved`, at most 500 members, each with a valid key, a clean name, a valid URL and a numeric `joined`, and no duplicate keys.

### `PeerStats`, `cleanStats`

What a server reports about itself with every heartbeat: `uptime` (seconds), `load1`, `cpus`, `mem` and `disk` (percent used). `cleanStats` accepts only finite, non-negative numbers within bounds (uptime 1e10, load and cpus 1e5, percentages 100) and returns null if any field fails.

### `peerStatus`

`lastSeen` is the last ping either way that got through. Seen within `ONLINE_MS`: `online`; within `OFFLINE_MS`: `late`. Otherwise `waiting` (shown as "checking…") while less than `OFFLINE_MS` has passed since `watchingSince`, then `offline`. `networksView` passes `max(member joined_at, myJoin, panelStartedAt())` as `watchingSince`, the same window `checkAlerts` uses: right after this server joins (the roster gives old members their own join time, days ago) or restarts (the stored `lastSeen` is stale), the page says checking instead of offline until the heartbeat had a minute to reach them.

## `src/lib/networks/stats.ts`

### `ownStats`

What this server reports about itself in every heartbeat, from the agent's `/sysinfo`. Cached for 8 s because every ping in and out carries it; the cache sits on `globalThis.__vpsnetStats` because the heartbeat loop and the peer routes can be separate module instances. The read races a 3 s timer; null while the agent does not answer, and the pings still go.

### `read`

Uses the `/` disk (else the first one). `mem` is `1 - mem_available_kb / mem_total_kb` and `disk` is `1 - free_bytes / total_bytes`, both as rounded percent (0 when the total is 0).

## `src/lib/networks/store.ts`

The My Networks tables in `panel.db`: `networks`, `network_members`, `network_invites`, `networks_dissolved`. `NetworkRow`, `MemberRow` and `InviteRow` mirror the columns. `MemberRow` fields: `live_name` (the name the member last reported in a ping), `last_in_at` (its last ping to us), `last_out_ok_at` (our last successful ping to it), `last_rtt_ms`, `out_error`, `stats_json`, `alerted_at` (when the offline alert went out; null = not alerted).

### `lastSeen`

The last ping either way that got through: the larger of `last_in_at` and `last_out_ok_at`, or null.

### `publishRoster`

Owner: sign the current member list as the next version (`roster_version + 1`) and keep it (`roster_json`, `roster_sig`), in one immediate transaction.

### `DISSOLVED_KEEP_MS`

90 days: how long the final list of a deleted network is kept for members that were offline when it was deleted.

### `dissolveNetwork`

Owner: delete the network. Signs a last list (`version + 1`, `dissolved: true`, no members), stores it in `networks_dissolved` (upsert), deletes the network locally and prunes old notices. Returns the last list, which tells every member the network is gone, and keeps it: a member that was offline gets it when it pings again (`dissolvedNotice`). Null when this server owns no such network. The network is read inside the transaction, not by the caller: a join in between would otherwise make the last list as old as the one the members already hold, and they would ignore it.

### `dissolvedNotice`

Owner: the signed last list of a network deleted here (within 90 days), for a server that still pings for it. Security note: whoever asks has to name the network's id, which only its members and the holders of a join code ever knew, and the list says no more than a join code does: the network's name and this server's key.

### `pruneDissolved`

Deletes notices older than 90 days.

### `createNetwork`

Inserts the network with this server as owner and as first member, then publishes roster version 1.

### `upsertMember`

Owner: add a server, or update the name and address of one joining again (keeps its `joined_at`).

### `readdressMember`

A member's new name and address, only while it is still a member: true when it was. The join route checks membership before it waits on the member's identity, and a member removed during that wait used to be written back by the upsert (and pushed to everyone in the next roster); an `UPDATE` cannot recreate it.

### `removeMember`, `deleteNetworkLocal`

Delete one member row; delete the network row locally (members and invites go with it).

### `applyRoster`

Takes a member list from whoever hands one over. It counts only when the network's pinned owner key signed it and it is newer than the one here. `pinnedOwner` is for joining, before there is a network row: the key comes from the join code. Results (`RosterResult`):

- `unknown`: no network row and no pinned owner.
- Throws "the member list is not signed by the network's owner" when the roster's owner differs from the pinned one or the signature fails.
- `stale`: this server is the owner (the owner's own list is the original), or the version is not newer.
- `dissolved` / `removed`: the list says dissolved, or does not contain this server; the local network is deleted.
- `applied`: upserts the network row (name, version, JSON, signature), deletes members not in the list, upserts every listed member including `joined_at`.

All in one immediate transaction.

### `removalNotice`

Owner: the signed notice for a server that pings but is no member (any more): the current roster version and a signature over `removalMessage(network, key, version)`.

### `applyRemoval`

A removal notice for this server, from the network's owner: drop the network. Only when its version is newer than the member list here, so an old notice cannot undo joining again, and only with a valid owner signature for this server's key.

### Invites (`createInvite`, `listOpenInvites`, `revokeInvite`, `checkInvite`, `claimInvite`)

`createInvite` stores a 16-byte id, the SHA-256 of a 32-byte secret and an expiry `INVITE_TTL_MS` (1 h) ahead, and deletes invites that expired over a day ago. `listOpenInvites` returns unused, unexpired ones. `checkInvite` says why a join code cannot be used, or null: it compares the secret hash in constant time and gives "this join code is not valid (revoked, or made for another network)", "... was already used; ask the network's owner for a new one" or "... expired; ...". `claimInvite` marks the code used; false means another join got it first, or it just expired (the `UPDATE` only matches an unused, unexpired row).

### `recordInbound`, `recordOutbound`, `setAlerted`

`recordInbound` stamps `last_in_at` and keeps the previous live name and stats when the ping carried none (`COALESCE`). `recordOutbound` stamps `last_out_ok_at`, rtt, clears `out_error` on success, or stores the error (first 300 chars) on failure. `setAlerted` sets or clears `alerted_at`.

### `MemberView`, `NetworkView`, `networksView`

Networks as the page and the MCP tool show them. Per member: this server is `self` with status `"self"`, its own current name (`ownName()`) and no error; others show their live name, else roster name. `hearing`: its pings reach this server (its `last_in_at` is within `ONLINE_MS`). `oneWay`: its pings stopped reaching this server while ours still reach it (our last successful ping within `ONLINE_MS`, its last ping, or its join time, older than `OFFLINE_MS`). `ownerName` is the owner member's name, else "unknown".

## `src/lib/networks/sync.ts`

### `membersExcept`

Members to tell about a change: everyone but this server and the keys in `skip`.

### `pushRoster`

Owner: hand a new member list to `targets` right away (`/api/peer/roster`, 5 s timeout each, in parallel). Best effort: a member that misses it gets it with its next ping to the owner.

### `takeDissolved`

The owner answered a ping with "that network was deleted" and its last member list. The answer itself is an unsigned error, so only this much is taken from it: a list for this very network that says dissolved, checked like any other one (signed by the owner key pinned at joining, newer than the list here). Anything else changes nothing. True when the network was dropped.

### `takeRoster`

A member list handed over by another server: apply it and log what it did to this one. `removed` and `dissolved` are audited (`networks.removed` / `networks.dissolved`, with `via=<where it came from>`). A refused list is a console warning and returns null.

## `src/lib/notificationEvents.ts`

`network.transfer_request`: another server asks to transfer items here ([panel-transfer.md](panel-transfer.md)).

### `NOTIFICATION_EVENTS`

The events the agent sends, defined in `agent/src/notify.rs` (`EVENTS`); a test there checks that this list has the same ids. The `network.*` ones come from the panel's My Networks heartbeat, sent through the agent. Each label says when the event fires. A notification channel with no events selected gets all of them, including events added by later updates.

## `src/lib/nsPair.ts`

The `dns.ns_pair` setting: the two nameservers every zone the panel creates gets, stored as `"ns1.example.com,ns2.example.com"`, the form the agent's `dns.rs::resolve_ns_pair` reads. Empty means the per-zone defaults `ns1.<zone>` / `ns2.<zone>`. A plain module (no `server-only`): the settings form and `setSettingAction` both use it.

### `nsPairFields`

The two names in a stored value, for the form's two fields (missing ones are "").

### `HOST`

A host name of at least two labels (at least one dot). A trailing root dot is fine (the agent strips it).

### `nsPairValue`

The value to store for the two fields, or what is wrong with them: both empty stores "" (per-zone defaults); exactly one filled is refused ("Fill in both nameservers, or leave both empty for the per-zone defaults."); each must match `HOST`; the two must differ ignoring case and a trailing dot.

## `src/lib/panelAccess.ts`

- `PANEL_ACCESS_KEY` = `panel.access_allowlist`: settings key of the panel access allowlist, applied by the agent to the panel's nginx vhost.
- `splitEntries`: entries from a comma-, space- or newline-separated list, trimmed and de-duplicated.

## `src/lib/passwordGen.ts`

Client-side password generator for the "Generate" buttons next to password fields. A plain module (no `server-only`) so client components can import it; uses the Web Crypto API (`crypto.getRandomValues`), never `Math.random`.

20 characters by default from letters, digits and a small set of symbols (`-_.!@#%+=`) that are safe to paste into any mail client or shell without quoting. The alphabets also leave out look-alike characters (no `l` in `LOWER`, no `I`/`O` in `UPPER`, no `0`/`1` in `DIGITS`). The result always contains at least one lowercase, one uppercase, one digit and one symbol.

### `pick`

Rejection sampling: bytes at or above `256 - (256 % alphabet.length)` are rejected so the modulo has no bias and every character is equally likely. Refills the 64-byte buffer when it runs out.

### `generatePassword`

Picks one character of each class, fills the rest from all of them, then shuffles with Fisher-Yates so the guaranteed classes are not always in front.

## `src/lib/privacy.ts`

Settings > Privacy, the part both the server actions and the MCP tools use: the four settings, what the agent reports about them, and the personal data request (what the server holds about one email address or IP address, and erasing it).

The settings are rows in `panel.db`. The agent reads the first three itself (also once when it starts); `privacy.server_geo` is the panel's alone. Every default is the behaviour from before these settings existed.

The file is organised in five parts, in this order: the settings, what the agent reports, the person asked about (subject parsing and matching), the panel's own records about the subject, and search and erase across panel and agent together.

### The settings

Keys: `privacy.log_ip` (`full` default | `masked`), `privacy.log_query` (`keep` default | `strip`), `privacy.retention_days`, `privacy.server_geo` (`on` default | `off`). `RETENTION_MIN_DAYS` = 7, `RETENTION_MAX_DAYS` = 3650. In `PrivacySettings`, `retention_days: null` means no limit.

### `retentionDays`

"Keep logs for N days", or null for no limit. Anything that is not a whole number from 7 to 3650 (one to four digits) counts as no limit: a value nobody could have saved here must never delete data.

### `serverGeoEnabled`

False only when the operator switched the server-location lookups off (any value other than `off` is on).

### `parseRetention`

A retention as it comes from a form or a tool: `""`, null or undefined = no limit; otherwise a whole number 7 to 3650 (number or digit string), else "Choose a whole number of days from 7 to 3650, or no limit."

### `retentionIsLower`

True when saving `next` deletes data that `current` still keeps (a limit replacing no limit, or a smaller limit); used to ask for confirmation.

### `PrivacyChange`, `savePrivacySettings`

Only the keys that are present are checked and written. Every given value is checked against what the setting allows first, then all are written together in one transaction: nothing is stored when one of them is refused, and an empty change is "Nothing to save.". Each written key gets its own `settings.set` line in the audit log (an empty retention is logged as "(no limit)"). Saving does not apply anything; `applyPrivacy` does.

### `privacyAgentError`

The agent's message without its `invalid input: ` / `conflict: ` prefix. An agent older than the privacy routes answers them with a bare 404 (no body), which becomes "The agent on this server does not have the privacy features yet. Update the panel, then try again." `ENOENT`/`ECONNREFUSED` become "The agent on this server is not running or cannot be reached."

### `cleanStatus`

The agent may add fields; the panel takes the ones it knows (`log_ip`, `log_query`, `retention_days`, `parts` with id, label, wanted, actual, ok, detail, and string `notes`), with safe defaults.

### `loadPrivacyStatus`

What holds on the server now (`agent.privacy.status()`), or why it could not be read.

### `applyPrivacy`

Tells the agent to bring the system to the stored settings. The settings stay saved when this fails; the failure goes to the audit log (`privacy.apply`, result `error`).

### `Subject`

`value` is normalised: an email in lower case, an IP in its shortest form. `forms` are the lower-case spellings to look for: an email also with `%40` for the `@` or fully percent-encoded, as it stands in a URL; an IPv4 address also as `::ffff:<address>`. An IPv6 address that only wraps an IPv4 one is that IPv4 address.

### `EMAIL_RE`

One address, nothing around it: no display name, no list, no spaces (local part 1 to 64 allowed characters, a dotted domain of valid labels; checked on the lower-cased value, total length at most 254).

### `shortV6`

An IPv6 address the way the URL parser writes it: lower case, zeros collapsed (via `new URL("http://[ip]/")`), or null.

### `parseSubject`

The error messages never repeat the value, because they can end up in the audit log. IPs longer than 45 characters or containing `%` (zone) or `/` (prefix) are refused. Messages: "Choose email address or IP address.", "Enter one email address, like name@example.com.", "Enter one IPv4 or IPv6 address, like 203.0.113.87 or 2001:db8::7.".

### `maskIp`

The masked form the logs use: an IPv4 address with its last number zeroed (`203.0.113.87` -> `203.0.113.0`), an IPv6 address cut to its first three groups (`2001:db8:85a3:8d3::7` -> `2001:db8:85a3::`). It expands `::` to the full eight groups before cutting.

### `subjectTag`

The audit log label for a subject, which must not hold the value itself: the kind and `hmac:` plus the first 12 hex characters of an HMAC-SHA256 of the value, keyed with `privacy-audit:<config.jwtSecret>`. It is keyed with a secret of this server because a plain hash of an IPv4 address can be found again by hashing all four billion of them, so the audit log would still have said which address was asked about.

### `standsAlone`

Whether the match at `[start, end)` is the subject itself and not a piece of a longer address: `203.0.113.8` inside `203.0.113.87`, `ann@example.com` inside `joann@example.com` or `ann@example.com.au`, `2001:db8::1` inside `2001:db8::1:2`. An erase replaces what this accepts, so it leans towards no. Rules: email, no local-part character before and no domain character after (and not followed by `.` plus an alphanumeric); IPv4, no digit or dot before, no digit after, not followed by `.digit`; IPv6, no hex digit on either side, no `:` continuing a group on either side, not followed by `.digit`.

### `subjectMatcher`

Finds the subject in free text (any letter case) and replaces it; `has` says whether any standalone match exists. `literalSpans` looks for an email (longest form first) or an IPv4 address as written; `v6Spans` reads every IPv6 address in the text and compares its shortest form, so each spelling of the same address is found. `unitAt` / `unitBefore` read `%3a` and `\x3a` as the one character they stand for.

### The panel's own records

`SAMPLE_COUNT` = 20 samples per source, each clipped to `SAMPLE_CHARS` = 500 characters (ending in an ellipsis). Source ids: `panel_users`, `panel_logins`, `panel_audit`.

- `usersSource` (email only): panel accounts with that address. Not erasable here; the note says to remove the account or change its email on the Users page.
- `loginsWhere` / `loginsSource`: rows of `login_attempts`. For an email it matches what stands after a `<purpose>:` prefix too, because attempts other than the password are stored that way (`totp:<email>`, `server-actions/auth.ts`). For an IP it matches every form. Erasable (deleted).
- `auditHits`: audit entries that name the subject in their target or message, newest first. SQL (`instr` on the lower-cased columns) narrows the table to rows containing one of `auditNeedles` (the spellings; for IPv6 the longest group of the address); `standsAlone` then drops the ones where it is part of a longer address.
- `erasedAs`: what an erase writes in place of the subject: `[erased]` for an email, the masked IP for an IP.
- `auditSource`: erasable; the entries are kept and the value replaced.
- `eraseLogins` deletes the matching sign-in records.
- `eraseAudit` returns "already in its masked form" without changes when the IP is already masked. Otherwise it collects all hits first (the rows are changed while the same table is read) and rewrites target and message in one transaction.

### `cleanSources`

The agent may add fields, and a source may come without some: take what the panel knows (positive integer counts, at most 20 string samples each clipped, booleans only when `true`).

### `SubjectSearch`

`sources`: the server's sources (from the agent), then the panel's own. `agent_error`: why the server's sources are missing; null when the agent answered. `searched_at`: ISO time.

### `searchSubject`

What the server and the panel hold about one email address or IP address. The panel's own records are always searched; when the agent cannot be asked, the result says so instead of failing as a whole. A panel source id also returned by the agent replaces the agent's. Audited as `privacy.subject.search` with the subject tag and "<n> records in <m> sources" (plus a note when the agent failed).

### `eraseSubject`

Erases the subject from the listed sources (1 to 50 ids, each matching `^[A-Za-z0-9_.:-]{1,64}$`): the panel's sign-in records (deleted) and audit entries (the value replaced) here, everything else through the agent, which acts on its erasable sources only. Never deletes a panel account (`panel_users` returns a failed item "Accounts are not deleted here: use the Users page."). An agent id with no result is reported as "The server did not report on this source."; an agent failure marks every agent id failed with the same message. The audit entry (`privacy.subject.erase`) names the kind and the HMAC tag, not the value, and its message holds ids, counts and outcomes only, because a `detail` may quote the value.

## `src/lib/quickInstallRecipes.ts`

### `QUICK_INSTALL_RECIPES`

The panel's static copy of the Quick install recipes (slug, name, description, default port, web UI flag), with `installed: false`, `bind: null` and `update_available: null` as placeholders for the live state. Ports: MariaDB 3306, PostgreSQL 5432, Redis 6379, Qdrant 6333 (gRPC 6334, via Docker), Docker 0 (no port), Nginx 80, pgAdmin 5050, phpMyAdmin 8081, Roundcube 8082, n8n 5678 (the Docker-run web tools are pgAdmin, phpMyAdmin, Roundcube, n8n).

The list must mirror every agent recipe that has a port (`quick_install.rs`): these ports mark routing slots as a service's, and a missing entry (Roundcube and n8n, which are listed last) once let the app domain pickers hand n8n's or Roundcube's subdomain to an app.

## `src/lib/rateLimit.ts`

Sign-in rate limiting over the `login_attempts` table. Limits: `PER_IP` = 5 failures and `PER_EMAIL` = 10 failures within `WINDOW_MIN` = 15 minutes.

### `KNOWN_ADDRESS_DAYS`

30: how long an address counts as the account's own after a sign-in from it. `lib/housekeeping.ts` keeps the successful `login_attempts` rows this long, so the two must agree.

### `checkLogin`

Refuses when the IP has 5 failures in 15 minutes ("too many attempts from this IP; wait 15 minutes"), or when the account has 10 and `knownAddressHasRoom` says no ("too many attempts for this account; wait 15 minutes"); `retryAfterSec` is the whole window (900 s). Otherwise allowed, with `remaining` the per-IP attempts left after this one.

### `knownAddressHasRoom`

Called when the per-account limit is reached: whether a sign-in from `ip` may still go ahead. True when `ip` is one of the account's own addresses and the failures that came from those addresses alone are under the limit.

Why: the limit counts failures from every address, so anyone who knew the admin's email could keep the account locked from anywhere: ten wrong passwords every 15 minutes. An address is the account's own when it is on the operator's trusted list (`panel.ip_allowlist`, matched with `ipAllowed`) or a sign-in for this account succeeded from it in the last 30 days. Failures from elsewhere no longer count against a sign-in from one of those.

Threat analysis: an attacker gains nothing from an address of their own, where both limits apply as before. From one of the account's own addresses (the same office, VPN exit or home connection) they have what they always had: the per-IP limit, and a per-account limit of the same size, which now counts the failures from the account's own addresses only. A whole trusted range or IPv6 /64 therefore still shares ten failures in 15 minutes. An address cannot be claimed: it is the one nginx saw the connection come from (`X-Real-IP`), and it becomes the account's own only through a correct password or the operator's list.

IPv6: the same /64 counts as the same address (compared as the top 64 bits of the parsed address). Privacy extensions give a device a new address in its /64 every day, so the exact one from last week's sign-in would never match.

### `recordLoginAttempt`

Inserts the attempt and returns the row id, for `markLoginSucceeded`.

### `markLoginSucceeded`

A login counts as failed from the moment it passes `checkLogin` until its password is verified: the caller records the attempt as failed first, then flips it here. Recording the failure only after the (slow) password check let any number of attempts sent at once all pass the limit first.

## `src/lib/redirects.ts`

Redirect rules (301 / 302) live in `panel.db` (table `redirects`) and are pushed to the agent as a whole per-domain set: the agent is a renderer, never a store. Every mutation therefore goes: write the row(s), then `syncDomainRedirects`.

### `listRedirects`, `listRedirectsForDomain`, `getRedirect`

Reads, ordered by domain, match mode, source path.

### `syncDomainRedirects`

Pushes the domain's complete rule set to the agent (`agent.redirects.put`), which rewrites `/etc/nginx/vps-redirects/<domain>/redirects.conf`, ensures the vhost includes it, tests and reloads nginx. An empty set removes the file.

### `agentErrorMessage`

The agent answers `{error, code}` JSON; this surfaces the sentence (`error`), not the envelope. A body that is not JSON falls through to the raw body, else the error message. Also used by other modules (for example `privacy.ts`).

### Validation (`isSafeDomain`, `parseCode`, `parseMatchMode`, `normalizeSourcePath`, `validateSourcePath`, `validateTargetUrl`)

Mirrors `agent/src/handlers/redirects.rs` so the form gets an immediate, specific message instead of a relayed agent error. The agent re-checks everything; this is UX, not the security boundary.

- `isSafeDomain`: lower-case dotted DNS name of valid labels.
- `parseCode`: `"301"` / `"302"`; `parseMatchMode`: `exact` / `prefix`.
- `normalizeSourcePath`: trims, and for prefix rules drops the trailing slash (`/blog/` == `/blog`); `/` itself is kept.
- `validateSourcePath`: must start with `/`, at most 512 characters, only letters, digits and `/ _ . ~ % -` (no spaces or query strings), no `..` segment, and not under `/.well-known` (reserved for Let's Encrypt validation), both read with percent codes resolved.
- `validateTargetUrl`: starts with `https://`, `http://` or `/`, at most 2048 characters, only URL-safe characters (no spaces, quotes, `$ ; { } \ < >`).

## `src/lib/serverAddress.ts`

### `ServerAddress`

Both fields are independently optional so callers can render whichever they have. `domain` is whatever hostname is known for this server (from `PANEL_HOST` or reverse DNS); `ip` is the resolved IPv4. Operators sometimes set `PANEL_HOST` to an IP literal, and the domain should still show (via PTR) on the dashboard, and vice versa.

### `getServerAddress`

Cached in the module for `TTL_MS` = 5 minutes.

### `resolveServerAddress`

Empty or unreadable `config.panelHost` gives both null.

- `PANEL_HOST` is a hostname: keep it as the domain and resolve forward DNS (`resolve4`, public addresses only) for the IP, then choose with `pickServerIpv4` against the interface addresses. Fall back to ipify if forward DNS fails (for example the operator has not wired up A records yet) or gives no public address. The public-only filter matters: Debian maps the server's own name to `127.0.1.1` in `/etc/hosts` (Settings > Server hostname writes the same line) and the local resolver answers from that file, so with the panel hostname as the server's hostname, new zones used to get `127.0.1.1` in every record. A failed forward lookup falls through to the interfaces and the probe.
- `PANEL_HOST` is a raw IP literal: return that IP (a private IPv4 is not used for records: `pickServerIpv4` over the interfaces, else ipify), and best-effort look up the domain via reverse DNS (PTR). On this kind of VPS the PTR is wired up for mail, so the dashboard can still show the friendly name even though `PANEL_HOST` is the bare IP.

### `interfaceIpv4s`

IPv4 addresses on this server's interfaces, loopback (internal) aside. The panel runs on the server itself, so these are the server's.

### `pickServerIpv4`

The address DNS records for this server should carry, by the agent's rule (`server_ip::Ipv4Facts::address`): the panel hostname's answer when it is on an interface; else a public address on an interface, since an answer that is not here is a proxy in front of the panel or the server the name used to point at (after a move), and records naming it sent mail and sites away; else that answer (1:1 NAT: the interface holds only a private address). Null when there is nothing.

### `looksLikeIp`

Dotted IPv4 or anything containing `:` (IPv6).

### `isPublicIpv4`

Not loopback, private, link-local, carrier-grade NAT or `0/8`: `0/8`, `10/8`, `127/8`, `169.254/16`, `192.168/16`, `172.16/12`, `100.64/10`. These are the ranges `install.sh` and the agent's `server_ip::is_private_v4` skip too.

### `fetchPublicIp`

`https://api.ipify.org`, 2 s timeout, no cache; the answer must look like an IP.

### `reverseLookup`

`dns.reverse` already returns FQDNs without a trailing dot on Node. Picks the first plausible name: it must contain a dot and not start with a digit (not a numeric ARPA reflection).

## `src/lib/serverSnapshots/links.ts`

`createLink` takes the route prefix (server transfers use `/api/transfer-pull/`); `listLinks` leaves out `xfer-` links ([panel-transfer.md](panel-transfer.md)).

One-time links another server pulls a server snapshot with (`/api/snapshot-pull/<id>#<secret>`). The secret travels in the URL fragment, which a browser or curl never sends: the pulling agent sends it in an `Authorization` header, so it is in no log. Only its SHA-256 hash is kept here (table `snapshot_links`).

"One-time but resumable": the first server that uses the link with the right secret is bound to it (its client id) and may ask for ranges until the link expires, it says it is done, or three times the file has been served. Any other server is refused.

### Constants

- `LINK_ID`: 22 base64url characters (16 random bytes).
- `LINK_TTLS_HOURS`: the lifetimes offered, 1, 24, 72 or 168 hours.
- `MAX_LINK_FAILURES` = 10: wrong secrets on one link before it is revoked.

### `LinkRow`, `LinkView`, `linkState`

`LinkView` is the row without `secret_hash`, plus a state: `revoked` (wins), `done` (completed), `expired`, `in use` (a client is bound), else `open`.

### `linkBase`

The address another server reaches this panel at (`ownUrl()` from `networks/identity.ts`), and a caveat when it is plain http: the file stays encrypted, but the link's secret then travels in clear. Without an HTTPS name it uses `http://<panelHost>` with the warning "This panel has no HTTPS name yet, so the link is plain http: the snapshot stays encrypted, but the link's secret can be read on the way. Set a panel hostname first if you can."

### `createLink`

16-byte id, 32-byte secret, expiry `ttlHours` ahead; returns the full URL with the secret in the fragment, the expiry and the warning.

### `secretMatches`

True when `secret` is this link's, compared in constant time over the hashes.

### `noteWrongSecret`

Counts a wrong secret for an existing link; true when that count reached 10 and revoked it.

### `bindClient`

Binds the link to `clientId` if nobody has it yet (records the time and IP). Returns `"claimed"` the first time, `"same"` for the server that holds it, `"other"` for anyone else. The bind is a single conditional `UPDATE`, so two servers cannot both claim it.

### `addServed`, `completeLink`, `revokeLink`

Add served bytes (ignored when not positive); stamp completion or revocation once (only if not already set).

### `revokeLinksFor`

Revokes every link of a snapshot, when the snapshot is deleted.

### `forgetOldAddresses`

Clears the address of the server that used a link, a week after the link ended.

### `listLinks`

Links for the Backups page: open and in-use ones, and those that ended in the last 7 days (the query keeps every link created in the last 7 days plus every link neither revoked nor completed, newest first). Never the secret (it is not stored; the hash is stripped from the rows too).

## `src/lib/serverSnapshots/passphrase.ts`

### `passphraseProblem`

The rule a server snapshot passphrase must meet, as the agent checks it (`agent/src/snapshot/format.rs` `check_passphrase`): at least 12 characters with three kinds of characters (lowercase, uppercase, digits, other), or at least 20 of any kind. Characters are counted as code points. The file holds every secret of the server and can be copied anywhere; the passphrase is all that protects it.

Pure: the snapshot form checks as the operator types, and the server action checks before anything is sent. Messages: "At least 12 characters.", "Under 20 characters it needs three of: lowercase, uppercase, digits, other characters.".

### `generatePassphrase`

30 random characters in dash-separated groups of five, from a 32-character alphabet with no `0`/`O`/`1`/`l` look-alikes: easy to copy, far past the 20-character rule. (32 divides 256, so the modulo is unbiased.)

## `src/lib/serverSnapshots/relay.ts`

Optional `agentPath` lets the transfer download stream from `/transfers/bundles/<name>` ([panel-transfer.md](panel-transfer.md)).

### `SNAPSHOT_NAME`

A snapshot's name (its file name without `.vpssnap.tar.zst.age`), checked the same way by the agent: `<host>-<YYYYMMDD-HHMMSS>Z`, host part lower-case letters, digits and dashes, up to 41 characters.

### `PASS_HEADERS`

What is passed on from the agent's answer: `content-type`, `content-length`, `content-range`, `accept-ranges`, `etag`, `content-disposition`, `x-content-type-options`.

### `relaySnapshotFile`

The agent's answer for one snapshot file (200, 206, 416, or the headers alone for HEAD), relayed as it streams over the agent's unix socket (`GET/HEAD /server-snapshots/<name>/file` with the agent bearer token): a snapshot is many gigabytes and only ever passes through, read as fast as the client takes it. `Range` / `If-Range` are passed on so a broken download resumes.

- `onBytes`: called with each chunk's size as it goes out (the pull link counts what it served).
- `onEnd`: called once, when the body ended or the client went away.
- `Cache-Control: private, no-store, no-transform`: `no-transform` because nothing on the way may compress or re-encode the bytes, or a resumed range would not fit the part already held.
- An agent error (>= 400 except 416) is buffered and returned with its status as JSON (body "download failed" when empty).
- HEAD and 416 return the headers only (the agent body is drained).
- Without callbacks the body is relayed directly. With them, a transfer that broke off (the agent connection dropped) also ends through the `close` handler, so what was sent before the break is counted; `end` runs only once.
- The agent unreachable gives 502 "agent unreachable: <message>".

## `src/lib/sslReconciler.ts`

### `settleUnwatchedSsl`

Called by the Domains pages for rows that asked for a certificate and have neither a result nor an error. A row `pollSslTaskAndReconcile` still follows (`watched`, on `globalThis`) is left alone. Otherwise a running task is followed again, and a request that ended without a certificate gets its reason in `last_ssl_error`, so the page offers Retry instead of "issuing..." after a panel restart.

### `pollSslTaskAndReconcile`

Background fire-and-forget watcher: polls the agent's task status until the SSL task `taskId` for `domain` settles, then updates `sites.last_ssl_error` / `sites.ssl_issued_at` so the `/domains` UI flips out of the misleading "issuing..." state.

Why poll instead of SSE: the existing `/api/tasks/:id/stream` route lives in Next.js and proxies the agent's SSE, but it requires a session cookie and routes through the panel itself. Direct unix-socket SSE from the panel to the agent would need a custom SSE parser. The agent already exposes a cheap `GET /tasks/:id` snapshot endpoint; polling that every 5 s is fewer moving parts than wiring up an SSE consumer for a job that usually finishes in under a minute.

Lifecycle: spawned via `void pollSslTaskAndReconcile(...)` from a Server Action right after the agent accepts the create/update. The polling outlives the action's response; Next.js running under `next start` keeps the Node process alive long enough for it to finish. It is not awaited: the first tick is scheduled with `setTimeout` (unref'd) and runs in the background. If the panel restarts mid-poll the worst case is a stuck "issuing..." until the next page load triggers another reconciliation (a safety net that may be added later; a known gap).

Behaviour:

- `POLL_INTERVAL_MS` = 5 s; `MAX_TOTAL_MS` = 15 min hard cap. Past the cap it stores "ssl task <id> did not finish within 15 minutes" as the site's SSL error and audits `sites.ssl_reconcile` as error; failures of that write are ignored (best effort).
- Agent transiently unreachable: try again on the next interval. `pending` / `running`: poll again.
- `succeeded`: `ssl_issued_at = now`, error cleared, audited ok.
- Failed: the last log line (at most 500 characters, else "ssl task failed") becomes the error message, so the `/domains` "Retry SSL" button has something meaningful next to it; audited as error.
- On settle it calls `revalidatePath("/domains")` and the per-domain detail page, so the next request re-queries `sites` and re-fetches the cert status from the agent. Without this, the row stayed on "issuing..." forever from the operator's perspective even though the cert was already on disk.
- Errors while writing the result are swallowed (best effort): the site row may have been deleted between create and reconcile.

## `src/lib/sslTaskResult.ts`

### `SslTaskResult`

Shape returned by the SSL server actions that hand back an agent task (renew a cert, issue the `mail.<domain>` cert): `{ ok: true, taskId (or null), message? }` or `{ ok: false, error }`. Shared by the server actions and the client-side `<SslTaskButton>` that follows the task, so it lives in a plain module both can import.

## `src/lib/tabTitle.ts`

`panel.tab_title` (`TAB_TITLE_KEY`): the panel's name in browser tabs, bookmarks and history. Pages put their own title in front ("Sign in - <name>") through the root layout's title template. Empty = `DEFAULT_TAB_TITLE` ("Bolt Panel"). A plain module: the Appearance form, its server action and the root layout share it. `MAX_TAB_TITLE` = 60.

### `tabTitleOrDefault`

The name to show for a stored value (trimmed, or the default).

### `tabTitleValue`

The value to store for what was typed (`""` = the default; typing the default itself also stores `""`), or what is wrong with it: whitespace collapsed; over 60 characters ("browsers cut tab titles short anyway"); control characters; and `%s`, refused because the title template swaps every `%s` for the page's own title.

## `src/lib/tailscale.ts`

### `TailscalePhase`, `tailscalePhase`

Where this server stands with Tailscale, from the agent's status: `unknown` (not installed, or an unrecognised state), `daemon_down`, `starting` (`Starting`, `NoState`), `needs_login` (`NeedsLogin`), `waiting_login` (a login task is running), `needs_approval` (`NeedsMachineAuth`), `running`, `stopped`. tailscaled answering (a `backend_state`) is what counts, since a hand install can run it under another unit; the systemd unit's state only explains a silent one (`daemon_down` when the unit is not active, else `unknown`).

### `PHASE_LABEL`, `phaseTone`

Labels per phase ("Connected", "Not logged in", ...). Tone: `running` ok; `starting`, `stopped`, `unknown` muted; the rest warn.

### `TailscaleCard`, `tailscaleCard`

What the Tailscale card on `/apps` shows. Built on the server from the status, so the card never carries the login link or the machine list. `ip` is this server's tailnet IPv4 while connected (else the first address, else null; null when not running).

### `splitArgs`

Splits what was typed after `tailscale` into arguments, the way a shell does for words and quotes (`'...'`, `"..."` where backslash escapes only `"` and `\`, and backslash outside quotes). Returns null when a quote is left open.

### `shellQuote`

One argument in single quotes (embedded `'` written as `'\''`), so bash hands it over untouched.

### `tailscaleCommand`

The command line `/api/terminal/exec` runs for the command box in the Tailscale dialog. It is always `tailscale` followed by the typed arguments as literal words, so the box runs tailscale and nothing else: `|`, `;` or `$(...)` reach tailscale as plain text. A leading "tailscale" typed out of habit is dropped. Errors: "A quote is not closed.", "Type a tailscale command, for example: status".

## `src/lib/tasksDb.ts`

Why this file lives on the panel side: the agent writes rows to the `tasks` table in `/var/lib/vps-panel/panel.db`. The panel opens the same SQLite file, so it reads it directly via `db()` instead of going through `agent.tasks.list()` over the unix socket. That mirrors how `/audit` is implemented (`audit.ts` also reads its own table directly from `panel.db`). Day-grouping in particular wants a few SQL queries the agent's list-200-newest endpoint does not support, and duplicating those over IPC is more code than reading the database.

Timestamps: the agent writes `started_at` / `finished_at` as RFC3339 (for example `2026-05-28T10:02:31.118809825Z`). Audit's `YYYY-MM-DD HH:MM:SS` format and RFC3339 both sort lexicographically, so the same range-comparison strategy works; the boundaries are just emitted as RFC3339 here instead of space-separated.

### `dayFmt`, `toTzDay`

A per-timezone cached `en-CA` formatter, giving `Date` -> `YYYY-MM-DD` in the configured timezone.

### `tzDayToRfc3339Range`

The RFC3339 range `[start, end)` for one calendar day in the configured timezone, used to pull task rows for a specific local day. It runs from this local midnight to the next local midnight (`tzMidnightUtcMs` of the day and the next day), not 24 hours, because the day the clocks change is 23 or 25 hours long.

### `listTaskDays`

Distinct calendar days (in the configured timezone) that have at least one task, newest first. Powers the prev/next pager on `/tasks`.

Implementation: for every UTC date with tasks, its first and last `started_at`, both converted to a timezone day. That keeps DST-straddling (and offset-straddling) UTC days from dropping a local bucket. The UTC dates are walked on the index on `started_at` (`idx_tasks_started_at`), newest first, one index lookup per step (`MAX(started_at) < day`, `MIN(started_at) >= day`), the same way `listAuditDays` does it. The earlier version grouped by `substr(started_at, 1, 10)`, which read the whole table, build logs included, once per date on each visit to `/tasks`.

### `listTasksForDay`

Tasks started within the given local calendar day, newest first, default limit 2000.

### `todayForTasks`

Today's timezone day as `YYYY-MM-DD`; a re-exported convenience for `todayInTz()`.

### `formatTaskTs`

RFC3339 UTC -> `DD/MM/YYYY HH:MM:SS` (24 h) in the configured timezone; null gives "-", an unparseable value is returned as is.

## `src/lib/terminalHistory.ts`

Per-folder command history for `/terminal` (table `terminal_history`).

The rule the UI promises: a command never appears twice in a folder, and re-running it moves it to the top. That is an upsert on `(actor_id, path, command)` bumping `last_used_at` (and `uses`): the UNIQUE index does the deduplication, so there is no read-then-write race between two tabs.

History is scoped to the exact directory string. `/srv/apps` and `/srv/apps/myapp` are separate lists by design: what you ran in one folder should not clutter another.

### Constants

- `PER_PATH_LIMIT` = 100: the most recent commands kept per folder; older ones are pruned on write.
- `MAX_COMMAND_LENGTH` = 4000: longer commands are almost certainly a paste accident and are not recorded (nor are empty ones).

### `normalizePath`

Trims and strips trailing slashes (empty becomes `/`). Trailing slashes and whitespace would otherwise fork one folder's history into several lists that look identical in the UI.

### `recordCommand`

Upserts, then prunes by rank rather than by age (keeps the 100 most recently used for that user and folder): a folder used twice a year keeps its history, a folder used constantly does not grow without limit.

### `historyForPath`

The folder's commands, most recently used first, default 50.

### `deleteHistoryEntry`

Filters on `actor_id` as well as the id: one admin must not be able to delete another's history by guessing a row id.

### `clearHistoryForPath`

Deletes the user's history for one folder.

### `recentPaths`

Folders this user has actually run something in, most recent first (default 12). Drives the "jump back to where you were working" list on the terminal page.

## `src/lib/theme.ts`

Panel theming. The whole palette is generated from a small config: one accent colour, three global "how loud should this be" dials, and optional per-shade overrides. `deriveTheme` turns that into every colour token `globals.css` uses: the accent family, the tinted dark surfaces, the borders and the text.

The hue offsets and saturation ratios were reverse-engineered from the original hand-picked purple, so `deriveTheme(DEFAULT_CONFIG)` reproduces those eleven hexes byte for byte. Switching the accent never "re-designs" the panel: it moves the same design around the colour wheel.

Why the dials exist: saturated colour on a near-black background vibrates. The chrome bleeds into the surfaces (they carry 38 to 50% of the accent's saturation), the glow variants push saturation above the accent's own, and an ambient wash sits behind everything. All three are legible design choices at low chroma and eye strain at high chroma, so all three are adjustable instead of baked in.

Shared by the server (renders the tokens onto `<html>`) and the client (live preview in the settings form), so this file must stay free of `server-only` and of any Node built-ins.

### `ThemeTokens`

- `accentFg`: readable foreground for text sitting on an accent-filled surface.
- `accentRgb`, `accent2Rgb`, `accentGlowRgb`, `bgRgb`, `textDimRgb`: `"R, G, B"` triplets, for `rgba(var(--accent-rgb), 0.35)` style call sites.
- `wash1`, `wash2`, `glowAlpha`: alpha of the two background radial washes and of the button bloom.
- `accentAdjusted`: whether the legibility floor moved the accent's lightness, and which way (`"lighter"` / `"darker"`); null when the accent was used as picked. It is reported rather than inferred from "the output hex differs from the input", because the dials change the hex too, without the floor ever engaging.

### `ShadeKey`, `SHADES`

The shades an operator can pin by hand; everything else is computed. `SHADES` lists them with group (Accent, Surfaces, Lines, Text), label and hint: accent (links, focus rings, button mid-tone), accentHover (link hover), accentGlow (inline code, paths, the bright gradient stop), accent2 (the dark gradient stop), accentFg (label text on a filled button), bg (the page behind everything), bgElevSolid (panels, popovers, the sidebar), bgElev2 (inputs, code blocks, table headers), border (card and input outlines), borderStrong (hover and emphasis outlines), text (body copy), textDim (labels, hints, secondary rows). Its order is also the canonical override order in `serializeThemeConfig`.

### `ThemeConfig`

- `vividness`: 0 to 1 multiplier on the accent family's saturation; 1 = the colour as picked.
- `tint`: 0 to 1 multiplier on how much hue the surfaces, borders and text carry.
- `glow`: 0 to 1 multiplier on the ambient background wash and the button bloom.
- `overrides`: hand-pinned shades; a present key wins over the derived value.

`DEFAULT_ACCENT` = `#b537f2`; `DEFAULT_CONFIG` has all dials at 1 and no overrides.

### `THEME_PRESETS`

Built-in themes. "Bolt Purple" is the shipped design at full strength and derives to the exact palette that was hard-coded in `globals.css`. Every other preset is deliberately dialled back: at full chroma a saturated hue on a near-black page reads as glare rather than as an accent, so they ship calm and the operator turns them up if they want more, rather than discovering the problem by installing one. Values (accent, vividness, tint, glow): Plum `#b537f2` 0.5/0.34/0.42, Indigo `#6366f1` 0.62/0.36/0.45, Azure `#3b82f6` 0.6/0.34/0.42, Olive `#a3e635` 0.42/0.3/0.34, Sand `#f5a524` 0.48/0.32/0.36, Dragon `#ff4400` 0.62/0.1/0.82, Venom `#81c80e` 0.65/0/0.72, Siren `#bb166e` 0.7/0.1/0.68.

The last three (Dragon, Venom, Siren) pair a strong accent and a strong wash with chrome dialled almost or entirely to grey. That is the combination the tint dial exists for: with no chroma in the surfaces there is nothing for a loud accent to vibrate against, so it can stay loud without glaring.

### `SavedTheme`, `MAX_SAVED_THEMES`, `MAX_THEME_NAME`

A theme the operator saved and named. At most 40 saved themes and 40 characters per name: this bounds the settings row, which is parsed on every page render.

### `normalizeThemeName`

Trim, collapse whitespace, strip control characters, cap the length; null for a name that is empty once cleaned. Removed (replaced by a space, then collapsed): C0/C1 controls, DEL, and the zero-width and bidi characters (`U+200B` to `U+200F`, `U+2028`, `U+2029`, `U+202A` to `U+202E`, `U+2066` to `U+2069`, `U+FEFF`) that would otherwise let a saved name reorder or hide the text around it in the preset grid.

### `parseThemeLibrary`

Parses the saved-theme library. Total, like `parseThemeConfig`: a malformed entry is dropped rather than throwing, because this is read on the settings page and a corrupt row must not take it down. Ids must match `^[A-Za-z0-9_-]{1,64}$` and be unique; names go through `normalizeThemeName`; at most 40 entries. Each config is routed through the same gate as the active theme (`parseThemeConfig`), so a saved entry can never carry a colour the live one could not.

### `serializeThemeLibrary`

Round-trips through `parseThemeLibrary`, so only clean data is stored.

### Colour helpers

`normalizeHex` accepts `#rgb` / `#rrggbb` (case-insensitive, `#` optional) and returns lower-case `#rrggbb`, or null; it is the only gate between a settings row and the inline style. `hexToRgb`, `rgbToHex` (clamped, rounded), `rgbToHsl`, `hslToRgb`. `luminance` is WCAG 2.x relative luminance; `contrast` the WCAG ratio.

### Legibility constants

- `L_MIN` = 42, `L_MAX` = 74: the lightness window the accent has to live in. Below it, accent-coloured text and 1px borders vanish against the near-black background; above it, the "glow" variants clip to white and the family collapses into one colour. The purple default (L 58.2) sits comfortably inside, so it is untouched.
- `MIN_INK_CONTRAST` = 4.5: `a { color: var(--accent) }` and `.code { color: var(--accent-glow) }` make both tokens body text, so both have to clear WCAG AA for normal text against the page background. The shipped purple sits at 4.61 / 6.05, just over the line, which is why the floor is enforced rather than assumed. The glow is genuinely the binding constraint for some hues: it is +11 degrees around the wheel, which pushes a mid blue further into the darkest part of the spectrum faster than its +3.6 lightness bump lifts it back out.
- `WHITE_FG_FLOOR` = 3.3: white stays the label colour on accent fills down to this contrast ratio. Calibrated to the shipped purple, whose worst gradient stop sits at 3.34: anything at least as legible as the shipped design keeps the dark-UI look; only genuinely pale accents (cyan, lime, amber) flip to a dark label.
- `ABSOLUTE_FG_FLOOR` = 3.0: below this the label is failing badly enough that looking good stops mattering; only then is flat black considered (see `deriveTheme`).

### `normalizeAccent`

Clamps the accent's lightness to `[L_MIN, L_MAX]`, then raises it in 0.5 steps (at most 100 steps, never past L 92) until both the accent and its glow variant (`h + 11`, `s * 1.092`, `l + 3.6`) reach 4.5:1 against the background. The background is a function of hue and saturation only (`h - 30`, `chroma * 0.38`, L 3.5), so it is already settled before the accent's lightness is: the check measures against the real one. Equal HSL lightness is not equal perceived brightness (a blue at L 42 is far darker than a yellow at L 42), so dark hues are lifted until they actually read against that background rather than trusting the HSL floor alone. `adjusted` (more than 0.5 lighter or darker than picked) is reported so the settings form can say what actually happened. It must not be inferred from "the hex changed": the dials change the hex too, and telling an operator their colour was lightened for contrast when it was really just desaturated by their own slider is worse than saying nothing.

### Wash constants

Alpha at glow = 1: `WASH_1` = 0.22, `WASH_2` = 0.14 (the two background washes), `GLOW_ALPHA` = 0.35 (the button bloom). Each is multiplied by the glow dial and rounded to 3 decimals.

### `deriveTheme`

Derives the full token set (from a config, or a bare accent string via `configFromAccent`). The hue offsets, saturation ratios and absolute lightnesses are the measured relationships inside the original purple palette. Surface lightness is absolute (not relative to the accent) so the panel stays a dark theme no matter how bright or dim the chosen accent is. `vividness` scales the accent family; `tint` scales the chrome on top of that, so "vivid accent, near-grey chrome" is reachable, which is the combination that stops a saturated hue from vibrating against near-black. At vividness = tint = glow = 1 every line is arithmetically identical to the palette that shipped hard-coded.

- The dials are re-validated here (`clamp01`), not just in `parseThemeConfig`: this is the last function before the values land in an inline style attribute, and it is also called with hand-built configs (presets, live form state). A NaN slipping through would render every token as the literal string `#NaNNaNNaN`.
- Chrome saturation (`chroma = s * tint`) is downstream of the accent's: dialling the accent to grey takes the surfaces with it unless `tint` says otherwise.
- Relationships (hue offset, saturation, lightness): accent (0, s, l); accent2 (-11, s * 0.854, l - 9.6); accentGlow (+11, s * 1.092, l + 3.6); accentHover (+0.4, s * 1.139, l + 6.9); bg (-30, chroma * 0.38, 3.5); bgElevSolid (-24, chroma * 0.5, 9.8); bgElev2 (-22, chroma * 0.49, 13.7); border (-24, chroma * 0.453, 20.2); borderStrong (-21, chroma * 0.475, 28.2); text (-30, chroma * 1.139, 97.6); textDim (-23, chroma * 0.325, 69.8).
- Overrides land before `--accent-fg` is chosen, so a hand-pinned gradient still gets a label colour measured against the colours actually used.
- Label colour: `.btn` fills with the accent gradient (glow -> accent -> accent-2), so the label has to be legible on all three stops. White is preferred (this is a dark UI) when its worst contrast is at least 3.3 or at least as good as the alternative; otherwise a near-black tint of the same hue (`h - 30`, saturation `min(s, 60)`, L 8), which is what pale accents (sand, olive, teal) get. Last resort: a mid-dark saturated accent (a deep orange or brown) can leave both preferred candidates under 3:1, because the hue-tinted ink is not actually the darkest available colour; then flat black is used if it does better. Flat black is uglier than ink that shares the accent's hue, so it is only reached once the nice options have failed; at that point legibility outranks the tint. A pinned `accentFg` wins over all of this.
- `accentAdjusted` is null when the accent is pinned: a pinned accent bypasses the floor entirely, so nothing was adjusted.

### `themeVars`

The accent-derived half of the palette, as a custom-property map. These land in the `style` attribute of `<html>` rather than in a `<style>` block, for two reasons: an inline style always outranks the `:root` rule in `globals.css` no matter which order Next flushes the stylesheet link and the markup in, and the settings form can mirror the exact same map onto `document.documentElement.style` for a live preview. `globals.css` keeps the full purple defaults so the app is never unstyled if this map is missing; the static half of the palette (radius, danger / warn / ok, fonts) lives only there and is deliberately not themed.

- `--bg-elev` is deliberately the same opaque colour as `--bg-elev-solid`. The old value was `rgba(20, 14, 36)` with no alpha, which browsers drop (see the note at `Topbar.module.css` `.updatePop`).
- `--scrim` is `rgba(bg, 0.62)`.
- `--wash-1` / `--wash-2`: the alpha of the two body radial washes. They are separate tokens rather than baked into `--gradient-*` because the wash is the single biggest source of ambient chroma, and turning it down is most of what "calmer" means.
- `--gradient-accent` (135deg glow 0%, accent 50%, accent2 100%), `--gradient-stripe` (90deg, transparent, accent, transparent), `--shadow-glow` (`0 0 24px rgba(accent, glowAlpha)`).

### `clamp01`

Strict on purpose: only a real, finite number counts (clamped to 0 to 1). Coercing instead would turn `null`, `[]` and `""` into 0, a silently colourless panel, when what those actually mean is "absent", which should keep the default.

### `parseThemeConfig`

Parses a stored theme config. Deliberately total: any shape of junk yields a usable config rather than throwing, because this runs in the root layout above every route. Accepts a bare hex string too, which is what the setting held before the dials and per-shade overrides existed. Every value is re-validated here rather than trusted from the database: these end up in an inline `style` attribute, so `normalizeHex` is the only gate between a settings row and the markup. Unknown override keys and invalid hexes are dropped.

### `serializeThemeConfig`

Round-trips through `parseThemeConfig`, so only clean data is ever stored. Overrides are emitted in a canonical order (the `SHADES` order) rather than insertion order: the settings form compares two serialised configs to decide whether there is anything to save, and pinning shades in a different sequence must not read as a different theme.

### `configFromAccent`

The default config with the given accent (falls back to the default accent when invalid).

## `src/lib/totp.ts`

TOTP for two-factor sign-in (library `otpauth`): 6 digits, 30 s period, SHA1.

- `newSecret`: a 20-byte secret as base32.
- `totpUri`: the `otpauth://` URI with issuer (default "Bolt Panel") and the email as label.
- `totpQr`: the URI as a PNG data URL QR code (error correction `M`, margin 1, scale 4).

### `verifyTotp`

Returns the 30 s time step the code belongs to, or null when it is wrong. It accepts a window of one step either side. Callers that sign someone in must also refuse a step at or below the last one they accepted (see `acceptTotpStep`): a valid code stays valid for up to 90 s, so anyone who saw it could otherwise use it again.

## `src/lib/uploadLimit.ts`

- `UPLOAD_LIMIT_KEY` = `files.max_upload_mb`: the `panel.db` setting for the largest file one upload may carry, in MB (MiB). Set in Settings > Panel > Uploads; read on every upload, so a change applies to the next one. Default `UPLOAD_LIMIT_DEFAULT_MB` = 100.
- `UPLOAD_LIMIT_MAX_MB` = 5120 (5 GiB): the most the rest of the path takes. The agent's `MAX_UPLOAD_BYTES` (`files.rs`) and the panel vhost's `client_max_body_size` for `/api/files/upload` are both 5 GiB.
- `uploadLimitMb`: the stored value floored and clamped to 1 to 5120.

## `src/lib/useFormActionState.ts`

### `useFormActionState`

`useActionState` for a `<form action={...}>` whose fields survive a refused submit. Put the returned ref (fourth element) on the form.

Why: React 19 resets a form after its action has run, failed or not. That wiped what the operator had typed under the error message, and a controlled `<select>` or checkbox snapped back to its first option or its state at mount while the component's state still held the operator's pick, so the form showed one thing and sent another. With the ref, the form's `reset` event is only allowed after a result with `ok: true` (clearing the uncontrolled fields, as before), and the component renders once more right after it (queued as a microtask, after the reset has landed) so React writes the controlled values back into the fields the reset touched. After any other result the reset is prevented and the form stays as the operator left it.

The form keeps its `action`, so pending state, `useFormStatus` buttons and the clicked button's name/value work as usual. Pass `formRef` when the component needs the form element too; it is kept pointing at it (and cleared on unmount).

## `src/proxy.ts`

The Next request proxy (the former middleware): CSRF origin check, the session gate for pages, and the per-request Content-Security-Policy nonce.

Next 16 runs `proxy.ts` only when it sits next to the `app` directory. This file used to be at the repo root while the app lives in `src/app`, so none of it ran; it must stay in `src/`.

### `COOKIE_NAME`, `PUBLIC_PATHS`

The session cookie is `vps_panel_session`. Public paths: `/login`, `/totp`, `/api/auth/refresh`, `/api/mcp`. `/api/mcp` is the MCP server endpoint consumed by external AI clients (Claude Desktop, Cursor, ...); it authenticates with a bearer token inside the route handler, not the cookie + JWT flow of the rest of the panel.

### `proxy`

1. Cross-site request forgery: a browser always sends `Origin` on a cross-site POST, so for every mutating method (POST, PUT, PATCH, DELETE) a foreign origin is refused here for every route (`originRefusal` from `lib/csrf`).
2. Server actions and API routes check the session themselves and answer in a form their callers understand (a `redirect()` the client follows, a 401). A redirect from here would break both. Neither answers with a document, so they pass through as they are, under the policy `next.config.ts` sets. Only a POST with the `next-action` header is an action call: Next renders a GET that carries the header as an ordinary page, so such a GET must not skip the session check. Every `/api/` path passes through.
3. Public paths get a page with a nonce.
4. Otherwise a valid JWT (`JWT_SECRET`, HS) with `typ: "access"` is required, else redirect to login; a missing `JWT_SECRET` is a 500 "server misconfigured: JWT_SECRET missing". A token with `needsTotp` is redirected to `/totp` for every other page.

### `page`

Lets a page request through with its own Content-Security-Policy: a fresh nonce, in the header the browser gets and in the request's copy of it. Next reads the nonce from the request and puts it on every script it emits (its bundles and the inline data it streams), so those run and an injected `<script>` does not. A server component that needs the nonce for a script of its own reads the `x-nonce` request header. The response header replaces the nonce-less policy `next.config.ts` puts on every path.

### `redirectToLogin`

Redirects to `/login?from=<path>` and deletes the session cookie.

### `config.matcher`

Excludes `_next/static`, `_next/image`, `favicon.ico`, `icon.svg`, `icon/`, `robots.txt`, `sitemap.xml` and `api/files/upload`.

- `icon/` is the themed tab icon (`src/app/icon/[stops]/route.ts`): the login page has to be able to load it without a session.
- `api/files/upload` streams files of up to 5 GB. Next copies the body of every request the proxy sees into memory and keeps only the first 10 MB (`proxyClientMaxBodySize`), so while it matched here every upload was cut to 10 MB and saved that way. The route checks `Origin` and the session itself.

## `src/server-actions/_dns_ensure.ts`

Deliberately NOT `"use server"`: these helpers are called only server-to-server (`sites.ts` `createSiteAction` and `panelHost.ts`, both behind `requireAdmin`). Marking the file `"use server"` would publish `ensureDnsZone()` / `findParentManagedZone()` as POST-invokable action endpoints with a caller-supplied `actorId` and no auth gate of their own. `import "server-only"` keeps them server-side and out of any client bundle without exposing them as actions.

### `findParentManagedZone`

Walks up the labels of `domain` and returns the first one that is already a managed PowerDNS zone, or null. For example for `mail.example.com` and zones `["example.com", ...]` it returns `"example.com"`. Used by `ensureDnsZone()` to avoid creating a spurious child zone when an A record in the parent is what the user actually wants. The domain itself is not a candidate. The client-side forms (`AddDomainForm.tsx`, `PanelHostForm.tsx`) duplicate this logic because "use server" modules cannot be imported into client components.

### `ensureDnsZone`

Ensures DNS exists for `domain`: either as a managed PowerDNS zone, or as an A record inside an already-managed parent zone. Idempotent. Never throws, so the caller's main operation (site create, panel host rewrite) is not rolled back. Returns a sentence for the operator when something was not done (null when all is well); it used to go only to the audit log, so "Site created" hid a failed zone. `opts.ipv6` is the Add domain form's IPv6 choice for a zone created here; left out, the agent applies the server default.

1. Already a top-level managed zone: just track it in `panel.db` (`INSERT OR IGNORE INTO domains`), audited "already existed".
2. Subdomain of a managed parent: add an A record (label relative to the parent, TTL 3600, this server's IP from `getServerAddress`) in the parent zone instead of creating a spurious child zone (which is what used to happen before this guard). Idempotent: skips the insert when the record already exists with the same content. A name already pointed at another host (A or CNAME with other content) keeps pointing there, and a warning is returned ("<fqdn> already points at ..., so no record for this server was added. Change it on the <parent> zone page if this server should serve it."): adding ours next to it made DNS round-robin between the two servers. Without a known public IP nothing is added and a warning says to add the A record by hand. Audited as `dns.records.create` on `<parent>/<label>/A` with the warning or what was done.
3. No parent zone: create a fresh top-level zone seeded with this server's IP (the original behaviour), track it in `domains`, audit with the zone's IPv6 state when the agent reports it.

Any error is audited (`dns.zones.create`, error) and returned as "DNS for <domain> was not set up: <error>".

## `src/server-actions/appComments.ts`

Comments shown in the `/apps` Comment column (table `app_comments`). `MAX_COMMENT_LEN` = 200. `APP_NAME_RE` (`^[A-Za-z0-9_-]{1,64}$`) covers panel app names and the folder names external apps go by.

### `listAppComments`

Map of app name -> comment. `async` only to satisfy `"use server"`; the SQLite read itself is synchronous.

### `setAppCommentAction`

Sets an app's comment, or clears it (deletes the row) with an empty one. A display note like app folders: it changes nothing on the server, so any signed-in user may edit it (`requireSession`, not admin). Whitespace (newlines included) collapses to single spaces, since it shows in one table cell. Audited as `apps.comment` ("(cleared)" when emptied); revalidates `/apps`.

## `src/server-actions/appFolders.ts`

Folders that group apps on `/apps` (table `app_folders`; the assignment is `apps.folder_id`). Folder names are at most 60 characters (`MAX_NAME_LEN`). Every action needs a session (not admin), audits, and revalidates `/apps`.

### `listAppFolders`

Every folder ordered by `sort_order`, then id. Used by the `/apps` server component to drive the per-folder section rendering. `async` only to satisfy `"use server"`; the SQLite read itself is synchronous.

### `listAppFolderAssignments`

Map of app name -> `folder_id` (or null) for all panel-managed app rows. Read directly off `apps` because the agent's `apps.list()` does not expose `folder_id`: it is a panel-only display concern, not something the agent needs to know about.

### `createAppFolderAction`

Requires a name; duplicates are rejected ("a folder with that name already exists") so the operator notices instead of silently getting two folders with the same label. New folders go to the end (`MAX(sort_order) + 1`).

### `renameAppFolderAction`

Same name rules (a clash with another folder is refused); audited with "<old> -> <new>".

### `deleteAppFolderAction`

Deletes a folder. Apps inside go back to the "Ungrouped" bucket (`folder_id = NULL`); app rows are never deleted here. A no-op if the folder is already gone, so a double-click on the delete button does not throw.

### `setAppFolderAction`

Moves (or unassigns) an app to/from a folder; `folderId === null` puts the app back in "Ungrouped". Validates that the folder exists so a stale UI does not insert dangling references, and that the app is panel-managed ("app not found (only panel-managed apps can be foldered)"). A refusal is returned (not thrown) for the picker to show: thrown, its message is replaced by Next in a production build.

### `toggleAppFolderCollapsedAction`

Toggles the folder's `collapsed` flag. Persisted so the UI state survives a page refresh or a different session. Returns void because the UI does not need confirmation: `revalidatePath` re-renders with the new row.

## `src/lib/panelAutoUpdate.ts`

`PANEL_AUTO_UPDATE_KEY` = `panel.auto_update`. `getPanelAutoUpdateStatus()` reads it (on unless `"0"`) and what the agent's `auto_update_loop` saved: `panel.auto_update.checked_at` (unix seconds, formatted in the panel timezone), `.result` and `.task`.

## `src/lib/backups.ts`

What the Backups page and its MCP tools share: intervals, weekdays, `runTimes` (every time of day a schedule runs), `plainError` (an agent refusal as a sentence), `bytes`, `when` and `restoreCommands` (without password or keys). Tested in `backups.test.ts` (`node --import tsx --test src/lib/backups.test.ts`).

## `src/lib/confirmUser.ts`

Asks the signed-in admin again: panel password and, when on, a two-factor code that was not used before, rate limited per bucket and audited. Used for app transfers and for showing the backup password. `needsTotp` tells a form whether to ask for the code.
