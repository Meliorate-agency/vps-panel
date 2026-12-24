# Server transfer (panel side)

My Networks > Transfer to…: the screens, the signed messages between the two panels, the background driver and
the MCP tools. The agent part (inventory, bundle, check, import, discard) is in
[server-transfer.md](server-transfer.md).

Decisions that shape the code (Adrian, 2026-12-17):

- Copy only. Nothing is removed from the sending server.
- Every incoming transfer is a request on the receiving server that someone there has to accept (in its panel or
  with the MCP tool `transfers.accept`). There is no switch to turn this off. A request expires after 24 hours.
- A new request is announced with the notification event `network.transfer_request`.

## How a transfer runs

The sender is A, the receiver B. Every arrow between them is a signed peer POST (`peerRequest` /
`readSignedRequest`, 64 KiB cap) to `/api/peer/transfer/<step>`; the bundle itself goes by a one-time pull link.

1. A: the person ticks items. `preflight` sends the manifest (from the agent's `/transfers/plan`) to B, which runs
   its agent's `/transfers/check` and answers. Nothing is stored on either side yet.
2. A: password (and 2FA when on) confirms; `send` stores an `out` row `waiting` and sends `request`. B stores an
   `in` row `pending` with the manifest and its own check, writes the audit line `transfer.request` and sends the
   notification. B checks again itself: what A says about B's check is never used.
3. B: Accept runs the check again (refused when nothing can be installed or the request expired), sets `accepted`
   and sends `answer` (`accepted` / `declined`). A then starts its agent's export with a fresh random passphrase
   (`packing`). Decline sets `declined` on both sides. When the answer
   does not get through, B asks again every minute (`sendAnswer`); only a clear no fails the row. The row is stored
   as not confirmed (`NO_ANSWER_YET`) together with `accepted` and cleared once A has taken the answer, so a restart in
   between does not lose it.
4. A (driver): when packing is done it makes a pull link (`createLink(bundle, 24 h, …, "/api/transfer-pull/")`)
   and sends `start` with the link, its secret and the passphrase, then keeps only the link (`installing`, the
   passphrase is cleared). If B cannot be reached it retries for an hour from the end of packing, with the same link,
   then fails. A 409 that says B is already pulling counts as taken (`stateThere`). A failed packing sends `start`
   with `abort`, which fails B's row (`giveUp`). A task the agent does not know any more (404) fails the row after
   10 minutes; any other failed question is asked again.
5. B (driver): `start` begins the agent's pull (`pulling`). When the download is done it reads the bundle's
   manifest with the agent's `/transfers/manifest` and refuses it unless every item in it was in the request that
   was accepted (A cannot slip in more than B agreed to). Then the import (`installing`), and at the end `done` or
   `failed` with the per-item results. The passphrase is cleared after a successful import; it is kept after a
   failure so Try again can resume.
6. A (driver): polls `status` while `installing` and copies B's final state and results. Once B is `done` or
   discarded it, it deletes its bundle and revokes the link. After a failure on B the bundle and the link stay until
   the link runs out (24 hours), so B can try again; the row is watched for a week and follows B (`followFailed`).

Progress. Each driver tick turns the running agent task's last log line into a `TransferProgress` (`progressOf`:
`stage` packing / downloading / installing, `percent` from a `progress N% | ...` line, else null, and the line)
and stores it in the row's `progress_json` without touching `updated_at`. A pushes its packing progress to B
with the `progress` step (only when it changed; B keeps it while `accepted`); B's `status` answer carries its
download / install progress, which A copies while `installing`. `toView` shows `progress` only when its stage
fits the row's state. The card draws Accept / Pack / Download / Install, a bar when there is a percent, and the
line; `transfers.list` in MCP returns it too. An older peer simply sends none.

7. Switch-over (A, on the finished card): Point DNS, Sync mail again and Remove from old server; see
   `cutover.ts` below.

States. Out: `waiting`, `packing`, `installing`, `done`, `failed`, `declined`, `expired`. In: `pending`,
`accepted`, `pulling`, `installing`, `done`, `failed`, `declined`, `expired`, `discarded`.

## `src/lib/transfers/types.ts`

Client-safe types and helpers shared by the screens and the server code: `TransferSelection` (mirrors the agent's
`Selection`), `TransferInventory`, `TransferManifest`, `TransferCheck` / `ItemCheck`, `TransferView`. `TRANSFER_ID`
is the id pattern (20 lowercase letters or digits), `REQUEST_TTL_MS` 24 hours. `manifestItems` flattens a manifest
into `{kind, name, detail, bytes}` rows (SSH keys use `sshItemName`: `user fingerprint`, as the agent's check
names them). `groupByDomain` puts zones, the sites and apps under them and their mail domain together; what has no
zone here comes back in `otherSites`, `otherApps`, `otherMail`. `selectionCount`, `cleanSelection` (drops
unknown keys and duplicates), `humanBytes`.

## `src/lib/transfers/clean.ts`

What the other server says is read here before anything is stored or shown: `cleanManifest`, `cleanCheck` and
`cleanResults` keep only the known fields with their types, limit lengths and counts, and take control characters
out. A manifest that does not fit is refused as a whole with a sentence. Rows already stored go through the same
functions when they are read (`parseManifest`, `parseResults`).

## `src/lib/transfers/store.ts`

The `transfers` table (one row per transfer and direction, primary key `id, direction`). `insertTransfer` is
`INSERT OR IGNORE` so a repeated request with the same id is harmless. `updateTransfer(id, dir, patch, onlyFrom)`
changes a row only while it is in one of the `onlyFrom` states and says whether it did; every state change goes
through it, so two ticks or a click racing the driver cannot both win. `ACTIVE_OUT` / `ACTIVE_IN` are the
unfinished states. `pendingIncomingCount` feeds the sidebar badge. `kind` is `transfer` or `mailsync` (with `parent_id`); the
lists show only transfers, with their syncs (`syncsOf`) inside. `cutover_json` holds the switch-over state
(`parseCutover`: B's addresses and name servers, the DNS records changed, the removal task). `toView` builds what the list shows
(`stateText` has the wording per direction and state).

## `src/lib/transfers/flow.ts`

Everything in "How a transfer runs". `TransferError` carries a message meant for the person (the peer route answers
it with 409; anything else is a 500 with a generic text). `peerOf` / `requireMember` refuse a server that is not
(or no longer) in that network. `startTransfers` starts the driver (every 5 s; `tickOut` and `tickIn`, each guarded
so ticks never overlap). Also `retryIncoming` (runs the pull or the import again, depending on how far it got),
`discardIncoming` (the agent's discard, then `discarded`; asked again while it goes on in the background), and `incomingForMcp` (unfinished incoming requests
with sender, items, sizes and B's check). The driver also clears the address of whoever used a link a week after it ended (`forgetOldAddresses` in
`serverSnapshots/links.ts`), every 6 hours. Audit lines: `transfer.request`, `transfer.accept`, `transfer.decline`,
`transfer.declined`, `transfer.send`, `transfer.receive`, `transfer.retry`, `transfer.discard`.

Mail sync rows (`kind = 'mailsync'`, `parent_id` = the transfer) use the same table, links and driver. A's
`syncMail` asks its agent to pack the mail that changed (`/transfers/mailsync/export`) and stores an `out` row
`packing`; the driver then sends `start` with `kind: "mailsync"`, `parent` and the domains. B accepts it without a
person only when the parent is a finished transfer from the same server and every domain came with it and was
installed (`acceptSync`); it pulls, checks that the bundle is a sync holding only those domains, and runs
`/transfers/mailsync/import`. B's `status` answer for a finished transfer also carries its addresses and name
servers (from the agent's `ns-pair`); A keeps them in `cutover_json`.

## `src/lib/transfers/cutover.ts`

- `pointDns`: for the names that moved (`movedNames`: app domains, site domains and `mail.<domain>` of moved mail
  domains, minus what B did not install), finds the zone each lives in here (`zoneFor`, the longest suffix), and
  changes every enabled A record holding the source's IPv4 (and AAAA holding its IPv6) to B's address
  (`planDns`). Records pointing anywhere else are left alone. Nothing is changed when the records of a zone cannot be read. The changes are kept in `cutover_json.dns`, so
  `pointDnsBack` can set exactly those records back (only where they still hold B's address). Names with no
  record here are reported. When a zone moved too, the card shows B's name servers to set at the registrar.
- Every enabled A/AAAA record in a zone that moved (and was installed on B) and holds the source's address is
  changed too, whatever its name (`movedZones`, the `wholeZones` argument of `planDns`): these are the same records
  B's import moved to its own address, so this server's copy answers like B's while the registrar still delegates
  the domain here.
- Temporary redirect until the name servers change (Adrian, 2026-12-19): the Confirm step of the wizard offers a
  tick, off by default and shown only when a zone moves, "Redirect … from here until the registrar changes the name
  servers". It is kept as `cutover_json.autoDns` from the moment the request is sent. `tickCutover` runs `pointDns`
  by itself (`autoRedirect`, audit line marked "redirect until the name servers change") as soon as the transfer is
  `done` and B's address is known, and stores `autoDnsAt` / `autoDnsError`. A failure is tried again, each time after
  5 minutes more, up to 12 times (`redirectDue`). `setRedirect(id, on)` turns it on or
  off: on an unfinished transfer it only sets the flag, on a finished one it runs `pointDns` or `pointDnsBack` now
  (audit `transfer.redirect_dns`).
- Name server watch: while records are redirected and B's name servers are known, `tickCutover` asks 1.1.1.1 and
  8.8.8.8 for the NS of every moved zone at most every 15 minutes (`watchNs`). A zone whose NS are all B's goes
  into `nsMoved` (audit `transfer.ns_moved`); the card shows "Waiting for registrar" or "Name servers changed" per
  zone. Nothing is changed automatically after that: removing the zone here stays with Remove from old server.
- `removeFromOld`: sends `removalManifest` (the transferred items minus those B did not install; zones only when
  ticked) to the agent's `/transfers/remove`. `tickCutover` (in the driver) records how it
  ended (`removalEnd`): `removedAt` is set only after a success. A failed or lost removal task leaves `removeState`
  `failed` and can be run again (every removal step accepts that its item is gone already); while the agent does not
  answer, it still counts as running. `parseCutover` clears the `removedAt` older versions stored for a failed one.
- Audit lines: `transfer.point_dns`, `transfer.point_dns_back`, `transfer.mail_sync`, `transfer.remove_source`.

## `src/app/(panel)/networks/CutoverPanel.tsx`

The "Switch over to …" steps on a finished outgoing card: how to test on B before DNS changes (a `curl
--resolve` line), Point DNS at new server / Point again / Point back here with the records that changed, the automatic redirect's
state and, per moved zone, whether the registrar points at B yet, Sync mail
again with the last syncs, and Remove from old server: lists what goes, an optional tick for moved zones, password
and 2FA code. After a failed removal the step says so and offers it again. Steps that make no sense after the removal
are hidden.

## `src/app/api/peer/transfer/[action]/route.ts`

One signed route for the six steps, with a per-step rate limit per IP: `preflight` 20/min, `request` 10/min,
`answer` 30/min, `start` 30/min, `status` 120/min, `progress` 60/min.

## `src/app/api/transfer-pull/[id]/route.ts`

The download for B's agent. Same as `snapshot-pull` (one-time link, the secret only in the fragment, bound to the
first client, resumable with Range, failures counted), but only for links whose bundle is `xfer-…`, served from
the agent's `/transfers/bundles/<name>` through the relay. `snapshot-pull` refuses `xfer-` links in turn.

## `src/server-actions/transfers.ts`

`loadTransferInventoryAction` (the agent's inventory, the target's name and URL, whether 2FA is needed),
`checkTransferAction` (plan plus B's preflight check), `sendTransferAction` (with `redirectDns`; password and 2FA with the same rate
limit as Server reset, then `send`), `acceptTransferAction`, `declineTransferAction`, `retryTransferAction`,
`discardTransferAction`, and for the switch-over `pointDnsAction`, `pointDnsBackAction`, `syncMailAction` and
`removeFromOldAction` (password and 2FA, own rate limit bucket). All need an admin.

## `src/app/(panel)/networks/transfer/page.tsx` and `TransferWizard.tsx`

`/networks/transfer?network=<id>&to=<member key>`. Three steps like Server reset (and its styles,
`serverReset.module.css`):

- Choose: one box per domain (its zone, sites, apps and mail domain), then sites, apps and mail without a zone
  here, PostgreSQL and MariaDB databases one by one, SSH login keys per user, root's key pairs. Each box has an
  "All" tick when it has more than one item. Ticking an app also ticks the databases it seems to use
  (`postgres_hints` / `mariadb_hints`), and says so; they can be unticked. Items the agent cannot move (`problem`)
  are shown but cannot be ticked.
- Check: every item of the manifest with B's verdict and reason. Items the person did not tick but that came along
  (an app's deploy key, a site's app) are marked "included". Per app: stop it during the copy, and leave it stopped
  afterwards (the second implies the first). Continue is off when B can accept nothing.
- Confirm: the redirect tick when a zone moves (off by default, see `cutover.ts`), password and 2FA code, then
  "Request sent" with what happens next.

The footer stays at the bottom of the screen on phones (`sticky`).

## `src/app/(panel)/networks/TransferList.tsx` and `transfers.module.css`

The Incoming and Outgoing lists on My Networks (unfinished and failed ones, and the rest for 7 days; at most 100). Each card shows the
sender or receiver, network, size, state, the items with B's verdict (and the result per item once installed),
notes and errors. A pending incoming card says to accept only from a server you
fully trust, and what that trust covers. Incoming: Accept ("Accept the N that fit" when some are blocked) and Decline while pending; Try
again and Discard after a failure (Discard asks first). A link to the task log when there is one. The page
refreshes itself every 10 s (`AutoRefresh`), so states move on without a reload.

## `src/lib/mcp/tools/transfers.ts`

`transfers.list_incoming` (read-only): unfinished incoming requests with their items and B's check.
`transfers.inventory` (read-only): what this server can transfer. `transfers.list` (read-only): outgoing and
incoming transfers with results and, for finished outgoing ones, the switch-over state. Starting a transfer,
pointing DNS and removing stay with a person in the panel.
`transfers.redirect_dns` (full keys only) takes `id` and `on` and calls `setRedirect` with "MCP" in the audit line;
`transfers.list` shows `redirect_until_ns_change` on outgoing transfers and a `redirect` block (on, applied_at,
error, name_servers_changed, waiting_for_registrar) in the switch-over state.
`transfers.accept` and `transfers.decline` (full keys only) take the id; they do the same as the buttons, with
"MCP" in the audit line.

## Changes to shared code

- `src/app/(panel)/networks/page.tsx`: Incoming and Outgoing sections (shown when there are any), and a
  "Transfer to…" link on every other member's row; the actions column is wider (`.rowActions` in
  `networks.module.css`).
- `src/app/(panel)/layout.tsx` / `src/components/Sidebar/Sidebar.tsx`: a red count on My Networks while requests
  wait for an answer (`countBadge`). The layout reads it on each full render, so it updates on navigation and
  refresh.
- `src/lib/agent.ts`: `agent.transfers.*` (inventory, plan, export, bundle, deleteBundle, check, pull, manifest,
  import, discard, status).
- `src/lib/db.ts`: the `transfers` table.
- `src/instrumentation.ts`: starts the driver next to the heartbeat.
- `src/lib/notificationEvents.ts` and `agent/src/notify.rs`: event `network.transfer_request`.
- `src/lib/serverSnapshots/links.ts`: `createLink` takes the route prefix; `listLinks` hides transfer links (the
  Server snapshots page shows only its own). `relay.ts`: optional `agentPath`.
- `src/lib/mcp/registry.ts`: registers the five tools; all but `transfers.accept` and `transfers.decline` are
  read-only.

Tested with two panels on one machine (each with its own database, identity and HTTPS name behind nginx), the
receiver's agent calls passed through to the real agent: a transfer of an app with its PostgreSQL database, a site,
a zone and a MariaDB database went from request to accept to pack, download and install, and both sides ended
`done` with the link revoked and the bundles deleted. A second request was listed and declined with the MCP tools
(accept afterwards was refused), and the sidebar count showed the waiting request. Screens checked at phone size.

Switch-over, same setup: Point DNS moved the app's A record to the receiver's address and Point back restored it;
Sync mail again added a message that arrived after the transfer and skipped the one already there; Remove from
old server (password) deleted the app, the mailbox and the mail domain with its files. Found and fixed on the way:
the wizard jumped back to its first step after sending, because the page re-rendered and loaded the inventory again.
