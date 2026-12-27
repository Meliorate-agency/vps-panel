# Panel pages, part 2

This is the per-file reference for the panel pages under `src/app/(panel)/` from `domains/[domain]` through `ssh-keys` (domains, the panel error boundary and layout, files, firewall, logs, mailboxes, networks, notifications, redirects, server snapshots, services, settings and SSH keys). It holds what the source comments in these files used to say before they were removed from the code: purpose, the reason behind each choice, contracts with the agent and other files, exact values, failure modes and CSS reasons. `docs/INTERNALS.md` is the overview; read it first for how these pages fit into the panel.

A note that applies to many pages below: several server pages call `requireSession()` as their first statement even though the `(panel)` layout already checks the session. That is deliberate: a client-side navigation renders the page without re-running the layout, so a page that relied on the layout alone would render for a signed-out visitor. Where this document says "checks the session itself", it means this.

## `src/app/(panel)/domains/[domain]/NginxCustomCard.tsx`

### `NginxCustomCard`

Server component: the "Custom nginx directives" card for one domain, used on the domain page (for a domain with a site row) and on the app page (for the app's domain, Node and Docker apps alike), so both edit the same `custom.conf`. Reads the current text from the agent; a failed read shows on the card instead of failing the page. A `<details>`, open with an "in use" badge when directives are set, so it stays one line on a phone otherwise.

## `src/app/(panel)/domains/[domain]/NginxCustomForm.tsx`

### `NginxCustomForm`

The editor of the "Custom nginx directives" card on the domain page: one monospace textarea (wraps, so long lines stay readable on a phone; 6 to 24 rows by content) and Save, which `saveNginxCustomAction` sends to the agent. Save is disabled until the text differs from the saved one, and "Discard changes" puts the saved text back. Submitted by hand (`onSubmit`) like `EditRoutingForm`, so React does not reset the textarea after the action. After a save the text is replaced with what the agent stored (normalised), and the notice says nginx -t passed and nginx was reloaded, or that the directives were removed. An nginx refusal is shown in full (`pre-wrap`, breaks anywhere) and the text stays in the box for fixing. `readError` shows when the agent could not read the current file.

When the current text could not be read, the textarea is read-only and there is Try again instead: a save would replace directives nobody has seen.

## `src/app/(panel)/domains/[domain]/RecordForm.tsx`

The add-record form on a domain's DNS page.

### `RecordForm`

- The form is submitted by hand (`onSubmit` with `startTransition`), not through `<form action>`. Through `<form action>`, React reset the form after a refused record too, wiping a long TXT/DKIM value along with the error. The fields are cleared only once the record is added.
- The `ttl` input is `required`: an emptied box reached the action as `Number("") = 0` and the record was served with TTL 0.

## `src/app/(panel)/domains/[domain]/ipv6Card.module.css`

Styles for the IPv6 card on a domain's page. The check list, spinner, rows and notes are the Settings > Mail ones (`settings/mailIp.module.css`); colours come from the theme variables only.

- `.top`: the state on the left, the switch on the right; stacked on a phone (it wraps).
- `.records`: what "on" means, one line per record, badge first.
- `.record`: `grid-template-columns: 92px 1fr` is the badge column of the check list below it, so the two line up.
- `.removeList`: in the confirmation, the records that go.

## `src/app/(panel)/domains/[domain]/page.tsx`

The detail page of one domain (`DomainDetailPage`): DNS records, routing, SSL, IPv6.

### `DomainDetailPage`

- Checks the session itself (see the note at the top).
- `boundApp`: a port slot bound to an app is edited from the app's page. Changing the port or removing routing here would desync the unit's `PORT`.
- `subSiteCount`: the count of sub-sites under this zone (for example `app.<zone>`, `blog.<zone>`) so the cascade-delete dialog can warn about them. The apex itself is excluded.
- `ipv6Status`: the routing form on this page creates a zone only for a name that has none (`!site && !zoneExistsInPdns && !parentManagedZone`), and only then does it offer the IPv6 choice, so the agent's IPv6 status is fetched only in that case.
- SSL status reconcile: the agent issues certs in a background task and never writes back to `panel.db`, so the page self-heals. If a cert is on disk but the row still shows pending, it marks the row issued for this and future renders.
- `<Ipv6Card key={domain}>`: keyed by domain so another domain's page starts with its own state.
- `settleUnwatchedSsl`: a certificate request nobody watches any more is settled (see `lib/sslReconciler.ts`).
- Records or zones that cannot be read are `ReadFailed` in their place.
- `<NginxCustomCard>`: shown for a domain with a site row.
- The records `<Table>`:
  - `layout="auto"` so the Name column sizes to its content (the longest FQDN in the zone). Type, Prio, TTL and Actions keep their explicit widths. Content has NO width: the browser gives it the remaining row width.
  - Long TXT values (DKIM, SPF) still need an explicit max-width on the inner wrapper to force wrapping; otherwise auto layout would let the column grow unbounded and push everything else off the right side of the viewport. The content wrapper has the hard cap `maxWidth: "min(560px, 50vw)"` with `overflowWrap: "anywhere"`, so a 1000-char DKIM TXT does not widen its column. Operators see the full value wrapped inside the cell, and the raw string is also exposed via the `title` tooltip for quick copy.
  - `scrollX` adds mobile-only horizontal scroll inside the card so the table does not push the whole page wider than the viewport on phones. `EditRecordRow` portals its edit popover to `document.body` to escape the wrapper's clipping context.

### `renderSslStatus`

While `ssl_requested === 1` and there is no `last_ssl_error`, it renders `<SslIssuingBadge label="SSL issuing..." />`, which re-renders the page until the reconciler settles the row, as on the domains list. A plain badge stayed on "issuing..." until a manual reload.

## `src/app/(panel)/domains/page.tsx`

The domains list (`DomainsPage`): every tracked site, DNS zone, agent-only vhost and DNS subdomain record, grouped by apex.

### `DomainsPage`

- Checks the session itself (see the note at the top).
- `?port=<n>`: lets cards on `/databases` and `/apps` deep-link operators here with mode=port pre-selected, so a one-click "Route subdomain" flow on the `QuickInstallStrip` lands them on a half-completed form (just type the subdomain and submit). Strictly validated as `1..65535`; anything else is dropped so a malformed URL does not break the form.
- `appBySite`: port slots that currently serve a panel app, so the Target cell can say which one (and why a delete or port change on that row is refused).
- `ipv6StatusP`: started early and awaited with the form below, because it reads the network interfaces.
- `mailTenants`: mail tenants. Their `mail.<d>` ACME-helper vhosts surface as agent-only rows, and those get an "Issue SSL" control when nothing covers the name.
- `ipv6Zones`: zones with IPv6 on, taken from the zone list itself (`z.ipv6 === true`), so there is no call per row.
- DNS subdomains (`recordsByZone`): subdomain A, AAAA and CNAME records that live inside a managed PowerDNS zone but have no site, vhost or zone entry of their own are surfaced as rows. So adding `mail` or `members` under `example.com` from the zone detail page makes `mail.example.com` / `members.example.com` appear here too instead of being invisible at the apex level. CNAMEs need this just as much as A/AAAA: a subdomain pointing at Vercel or Netlify is still "a domain you own" that deserves a row.
- `subSiteCountByZone`: per-zone count of tracked sub-sites (anything in `sites` that is a subdomain of a managed zone). It powers the "deleting will also wipe N sub-sites" line in the cascade-delete dialog. Rows with `mode === null` are skipped: a DNS-only row is not a "site". Inside the loop an `apex` value is computed but not used; `void apex` only suppresses the unused-variable warning.
- When the sites or the zones cannot be read, a `ReadFailed` line stands above what is known; "No domains yet" only shows when both were read.
- `sp.warning` banner: a removed site whose nginx reload failed.
- `sp.error` banner: delete actions redirect here with the refusal reason (a bound app keeps its slot until the app page releases it).
- The `<Table>` uses `scrollX="content"`: domain names stay on one line, and a row wider than the card scrolls inside it instead of running past the card and the page. Column widths are hints: the table shrinks wrappable cells (Target) first, then scrolls; the SSL cell and the names never wrap.

### `getApex`

The registered domain of a name: labels are taken off while `isSubdomainName` (`lib/domainName.ts`) says it is a subdomain, so `shop.example.co.uk` is grouped under `example.co.uk`.

### `BuildArgs`

- `subSiteCountByZone`: count of tracked sites whose name is `*.<zone>` (excluding the apex itself), per zone.
- `appBySite`: the panel app bound to each port-mode site (site domain -> app name).
- `mailTenants`: mail tenants (apex names). Their `mail.<d>` helper vhosts get an "Issue SSL" control when no cert covers the name.
- `ipv6Zones`: zones with IPv6 on; their DNS cell carries an IPv6 badge.

### `buildGroupedRows`

- `zoneOnAgent`: a DNS-only zone whose name the agent also serves (the panel host on the apex, say) is listed once, as the agent's row with the zone's DNS badge and delete. Listed twice it had a duplicate key, and the zone's row offered Install SSL, which the existing vhost refuses.
- `untrackedOnAgent`: the same for a PowerDNS zone the panel does not track yet: one row, the agent's, with the untracked badge and Adopt.
- Managed zone row: its `DomainDeleteButton` cascade-delete wipes the PowerDNS zone (and every record under it), the apex nginx vhost, and every tracked sub-site under the zone. Mailboxes, DKIM keys and certs are preserved on disk.
- Agent-only rows, `canRemove`: the destructive "Remove from agent" only makes sense for plain external vhosts (`vhostKind` `external` or `site`). Removing the panel-host vhost would lock the user out; app vhosts are managed by the Apps page, not here. A live mail tenant's `mail.<d>` helper vhost (`isMailHelper`) answers the HTTP-01 challenge that renews its mail cert (and any site cert carrying `mail.<d>`), so it is not removable either.
- Where an agent row also carries the zone's delete: the zone's delete leaves panel-host and app vhosts in place (it only removes site and external ones).

### `withIpv6Badge`

A zone with IPv6 on gets an IPv6 badge under its DNS badge; otherwise the cell is returned unchanged.

### `renderValidCert`

Badge + date + the right control for a live cert: Renew when the name owns the cert, "via <parent>" when it is a SAN on the parent's cert (`mail.<d>`, `www.<d>`); the parent's Renew covers it.

### `renderAgentOnlySslCell`

- Panel host without a cert (`vhostKind === "panel-host" && !s.cert_exists`): the operator cannot use the generic Install SSL flow (it would create a colliding `site-<host>` vhost and could lock them out). The cell sends them to Settings -> Panel hostname, which goes through the dedicated `/system/panel-host` endpoint: it issues the cert, re-renders the panel vhost atomically and flips `COOKIE_SECURE`.
- `mail.<d>` of a mail tenant with nothing covering it (`mailHelper` and no cert with `days_remaining >= 0`): this is the hostname mail clients connect to, so a dash here means "IMAP/SMTP show the wrong cert". One click asks the agent to re-issue `<d>`'s cert with the mail SAN (or a standalone `mail.<d>` cert) and rewire Postfix and Dovecot.

### `renderCertOnlyCell`

Expired (`s.cert_exists && days_remaining < 0`): the cert is still on disk and the fix is a renewal, so Renew stays reachable. This used to fall through to "issuing..." / "off" and hide the button exactly when it was needed.

### `renderSslCell`

- DNS-only zone (apex or otherwise): no nginx vhost yet. The one-click action (`installSslAction`) creates a default static-folder site at `/var/www/<domain>` with `issue_ssl=true` and lets `pollSslTaskAndReconcile` flip the badge once the cert lands.
- Expired: same rule as `renderCertOnlyCell`, Renew stays reachable (it used to fall through to "issuing..." / "off").
- Issuing: renders the client `SslIssuingBadge`, which re-renders the page every few seconds until the reconciler has flipped this row, so the operator never has to reload.

## `src/app/(panel)/error.tsx`

### `PanelError`

- A Client Component, because Next.js error boundaries must be Client Components (`"use client"`).
- The fallback for any error thrown while rendering a panel page or by a server action. Without this boundary one failed action replaced the whole panel with Next's error screen. In production the server hides the real message and sends only a digest, so the page says where to find it. The actions behind Delete, Restart, Adopt, Renew and the like return their refusal instead of throwing it, so those show the reason next to the button rather than landing here.
- The `retry` prop is the name since Next 16.3; it was `unstable_retry` in 16.2, and this file still asked for that name, so "Try again" threw and did nothing. `reset` is accepted too.

## `src/app/(panel)/files/[root]/FileBrowser.tsx`

The file manager itself, a client component over one jailed root.

### `ErrorState`

An error to show: a sentence, or `{ summary, items }`, a summary with one line per item that a move or a move to Trash refused.

### `agentSentence`

The agent's sentence out of an action's error. A refusal of the whole request reaches the panel as `agent <status>: <JSON body>`; per-item errors keep the agent's `"conflict: "` / `"invalid input: "` prefixes. When the part after the status is not JSON, the body is kept as it is (the `JSON.parse` failure is swallowed on purpose). Those prefixes are then stripped from the sentence.

### `itemErrors`

A failed move or move to Trash of `count` items, parsed from `moveAction`'s / `trashAction`'s `"Moved N[ to Trash], failed M: <item>: <why>; ..."` text: what did go, then each refused item with the agent's reason.

### `joinPath`

Joins a directory path and a name, both relative to the root.

### `formatTs`

`"2026-08-15T14:03:07Z"` -> `"2026-08-15 14:03"`. Sliced rather than locale-formatted so the server and client render identical markup.

### `previewKind`

What the preview modal can render (`image`, `pdf`, `text`). SVG and HTML are excluded on purpose: the agent refuses to serve them inline (they can carry script, and the panel's own origin is what would run it), so they would render as a broken frame anyway. They are downloaded instead.

### `TEXT_PREVIEW_LIMIT`

`512 * 1024` bytes: the cap on what the text preview pulls down. A 200 MB log should not be streamed into a `<pre>` just because it ends in `.log`.

### `putFile`

POSTs one file, reporting progress as it goes. It uses XHR rather than `fetch` purely for `upload.onprogress`: fetch still cannot report request-body progress in any shipping browser, and an upload with no feedback is indistinguishable from a hung one.

### `errorText`

Pulls the agent's error text out of a JSON body, falling back to the raw body, which for a proxy-level rejection is HTML, not JSON.

### `FileBrowser`

- Navigation updates the URL with `history.pushState` and swaps the listing in place, so clicking through a deep tree does not cost a full route render. Back and forward load the folder of the address the same way (`popstate`). `navSeq`: only the newest folder opened is shown, and a listing read again after a change (`refreshAfterChange`) is dropped when the operator moved on.
- `nameUnreadable`: a locked entry whose name has characters the panel cannot read is listed, but cannot be opened, picked or dropped on; the row says to rename it in the terminal.
- `maxUploadMb` is the upload limit from Settings; the upload route enforces it too, and this check only saves sending a file that would be refused.
- The component body is laid out in sections: state, drag and drop, upload / download / preview, mutations, render.
- State:
  - `dropTarget`: which drop target is lit: a directory name, `".."`, or `crumb:<path>`.
  - `dragPaths` (ref): `dataTransfer` cannot be read during `dragover`, so the dragged payload lives here too.
  - `uploading`: upload progress: which file, how far through the batch, and how far through this file.
  - `fileDrag`: true while a drag carrying OS files is over the list.
  - Focus effect: `ConfirmDialog` focuses its Confirm button on open, which lands AFTER the input's `autoFocus` and steals it. For the `newFolder`, `newFile` and `rename` dialogs the effect claims focus back once, on open (focus and select the name input), so the dialog is immediately typeable.
  - Error scroll effect: a refused drop happens down in a long list while the error banner is above it, so when an error appears with no dialog open the banner is scrolled into view (`block: "nearest"`).
  - `pathRef`: the folder on screen now, for work that finishes after the operator may have moved on (an upload keeps running while they browse).
  - `previewSeq`: bumped per preview opened or closed, so a slow text fetch for an earlier preview cannot fill in a later one.
- Drag and drop:
  - `onDragStart`: dragging an unselected row drags just that row; dragging a selected one takes the whole selection with it.
  - `dropInto`: dropping onto the folder something already lives in is a no-op, not an error worth a banner. On failure the selection is kept so a retry acts on the same items; clearing it made a retried Rename do nothing and a retried Delete trash zero items.
  - `leaveDrop`: `dragleave` fires every time the pointer crosses into a CHILD element, so clearing unconditionally makes the highlight strobe as you move across a row. It only clears when the pointer has genuinely left the row's subtree (`relatedTarget` outside it).
- Upload / download / preview:
  - `uploadFiles`: uploads run sequentially, not in parallel. The agent aborts an upload that would push the filesystem under its free-space floor, and three concurrent 2 GB streams would each pass that check on the way in and collectively blow through it.
  - Only one batch at a time: the upload button is disabled meanwhile, a drop is not, so a drop during a batch is refused with the notice "An upload is running: drop these files again when it is done." A second batch used to run next to the first, take over the Cancel button, and leave the first one with no way to stop it.
  - A cancelled upload `break`s out of the loop so the remaining files are not started.
  - After the batch, it re-reads the folder being shown (`pathRef.current`), which is not the upload's folder if the operator browsed on meanwhile: showing the upload folder's listing again put them back in it under the other folder's URL.
  - The file input's `value` is reset to `""` before uploading so re-picking the same file still fires `change`.
- Mutations (`runDialog`):
  - A refusal is shown in the dialog, which stays open: on the page behind it the refusal went unseen and the click looked like it did nothing. Delete refusals go through `itemErrors(..., true)`, others through `agentSentence`.
  - A successful delete says "Moved N items to Trash. Restorable for 30 days."
  - The selection is kept when the action failed, for the same reason as in `dropInto`.
- Render:
  - The path under the title is the breadcrumb (`.pathCrumbs`): click a part to go there, drop onto one to move the dragged items into it.
  - The error banner shows only while no dialog is open (`error && !dialog`): while a dialog is open, its own copy is the one in view.
  - The list's `onDragOver`: an OS-file drag advertises the `"Files"` type; an internal row drag does not. Checking that is what keeps "move this row" and "upload from my desktop" from fighting over the same drop. Nothing is accepted when `listing.writable` is false.
  - Row `onDragOver`: only folders accept a drop, and never the folder being dragged.
  - The "N selected" count is counted from the listing (`selectedEntries`), not from the `selected` set: a selection kept after a partly failed delete still names the items that did go, and counting the set would include them.
  - The name input's Enter runs the dialog only when not `pending`: a second Enter while a submit was running sent it twice.
  - The preview `<img>` carries an `eslint-disable-next-line @next/next/no-img-element` because the image is served through the agent proxy, not an optimisable static asset.

## `src/app/(panel)/files/[root]/page.tsx`

### `FilesRootPage`

- One jailed root, browsed at `?path=<relative>`. The path lives in the query string rather than a catch-all segment so real filenames (spaces, `#`, `%`, non-ASCII) survive a round trip without fighting segment encoding.
- `/files/trash` is a sibling static route and wins over this dynamic one; no root is named `trash`, so nothing is shadowed.
- Admins only: listings are read as root, like download and upload.
- `<FileBrowser key={path} ...>` is keyed on the path, so a full render with another `?path=` starts with the right listing.
- When the folders cannot be read the page shows `ReadFailed` instead of "not found".

## `src/app/(panel)/files/files.module.css`

The stylesheet has two parts: the roots screen (from `.rootGrid`) and the browser (from `.bar`).

- `.pathCrumbs`: the orange path under the title doubles as the breadcrumb.
- `.crumbDrop`: a breadcrumb lit up as a live drop target. Dragging onto an ancestor is how you move something "up" without navigating there first.
- `.rowDrop`, `.row.rowDrop:hover`: highlight for the folder currently under the pointer during a drag.
- `.dropRoot`: full-surface drop zone for "drop here to move into the current folder".
- `.uploadNote`: shown when the bytes are up but the request is not answered yet: the agent is still fsync'ing and renaming. Without it, 100% looks like a hang.

## `src/app/(panel)/files/page.tsx`

### `FilesPage`

- The roots screen, deliberately NOT a listing of `/`. The agent runs as root, so a file manager that opens at the filesystem root is a root file manager one mis-drop away from an unbootable box. Instead the page lands on the handful of directories the panel actually owns, each of which is a jail the agent enforces. `/` is still reachable, as the last card, marked for what it is.
- Admins only: listings are read as root, like download and upload.
- The escape hatch (the root with id `fs`) renders apart from the everyday roots (`normal`) so it reads as a deliberate choice rather than the seventh item in a list.

## `src/app/(panel)/files/trash/TrashTable.tsx`

### `TrashTable`

Restore puts an item back at its original absolute path and fails loudly if something already occupies it: a restore must never silently overwrite the thing that replaced it. A refusal is shown in the dialog that is open, and the list is read again after every change.

## `src/app/(panel)/files/trash/page.tsx`

### `TrashPage`

- Everything deleted from `/files` lands here rather than being `rm`'d. The agent's purge loop collects entries older than 30 days; until then a delete is a mistake you can walk back.
- Admins only: the names and paths of deleted files are as sensitive as the listings.
- A list that cannot be read is `ReadFailed`, not an empty trash; the reason is logged.

## `src/app/(panel)/firewall/Fail2banPolicyForm.tsx`

### `ALL_JAILS`

`["sshd", "postfix-sasl", "dovecot"]`. Mirrors `agent/src/handlers/firewall.rs::KNOWN_JAILS`; the setup wizard uses the same list, and all three must be kept in sync. Unchecking a jail writes `enabled = false` to the drop-in conf, so the operator can disable a jail in one click instead of editing files by hand.

## `src/app/(panel)/firewall/EnableUfwForm.tsx`

### `EnableUfwForm`

Enable UFW. When the agent says that only some addresses can use SSH (`limitedSsh`), the answer is shown with three choices: turn it on and keep the rules (`keep_ssh_rules`), open SSH for everyone and turn it on (`open_ssh`), or cancel.

## `src/app/(panel)/firewall/JailsTable.tsx`

### `Props`

- `unbanIpAction`: pre-bound by jail in the parent, as `unbanIpAction.bind(null, jail, ip)`.
- `unbanAllAction`: bulk unban plus a restart of fail2ban for the given jail.
- `fetchFailedByIp`: reads `/var/log/fail2ban.log` and counts attempts per IP for the jail.

### `JailsTable` / `toggle`

A jail's details are lazy-loaded on first expand (or re-loaded when the cached entry is an error); subsequent expands keep the cached data until the user explicitly hits Refresh.

## `src/app/(panel)/firewall/PortForm.tsx`

### `PortForm`

- `dismissed`: the refusal the operator cancelled, or edited the port after; its confirmation no longer applies.
- `refusal`: the agent refused to block a port the server needs, or to open a database port to everyone (a 409, `needsForce === true`; `intent` says which). Only the "Block it anyway" or "Allow it anyway" button sends `force`, and only for the port it refused.
- Enter in a field submits with the form's first submit button, which is "Block it anyway" while it is shown, so while a refusal is shown Enter in an input is intercepted (`preventDefault`) instead of forcing the block.

## `src/app/(panel)/firewall/page.tsx`

### `FirewallPage`

- Checks the session itself (see the note at the top).
- The UFW status line is a `div`, not a `p`: the Enable button inside it is a form, and a form inside a paragraph is invalid HTML that broke hydration of this page.
- `status.warnings` (database ports allowed from anywhere) are shown above the rules, in red when something listens there publicly.
- The status badge says `unknown` when there is no answer from the agent: no answer is not "inactive". Without an answer the open ports are `ReadFailed`, not an empty table. Jails that cannot be read are `ReadFailed`; while fail2ban is stopped a plain line says there are none.
- Open ports table (`scrollX="always"`, `maxRows={12}`): all columns get explicit widths (Port `90px`, Proto `80px`, Bound to `220px`, Exposure `110px`, Process `320px`) so the table has a real intrinsic width (about 870px) and triggers horizontal scroll inside its purple card on mobile instead of squeezing the bound-address and process strings.
- The ports are sorted smallest port first; on the same port, tcp before udp, for a stable visual order across renders.

### `RulesByProto`

Each protocol bucket (tcp, udp, other) is sorted by `byPort`: numerically ascending by port, or by the start of a range like `"8000:9000"`. It falls back to a lexicographic tiebreak on the display string so entries that are not pure numbers (for example `"from 1.2.3.4 to any port 22"`) still land in a stable order.

### `portKey`

Pulls the first integer (up to 5 digits) out of the display string. Handles `"22"`, `"80"`, `"8000:9000"` (sorts by 8000), and odd forms like `"to any port 22"` (sorts by 22). Non-port entries return `+Infinity` so they cluster at the end of their bucket rather than at port 0.

## `src/app/(panel)/layout.tsx`

Passes `incoming` (transfer requests waiting for an answer, `pendingIncomingCount`) to the sidebar ([panel-transfer.md](panel-transfer.md)).

The `(panel)` layout: session check, setup redirect, sidebar, top bar.

- `mcpOn`: the sidebar's MCP item shows whether AI agents can connect (a token is set, `getMcpTokenInfo() !== null`). The MCP actions revalidate, so the badge follows a change at once.
- `NavPendingProvider` / `NavPendingContent`: while a sidebar link is loading, the content area shows the skeleton instead of the old page (see `NavPending.tsx`).

## `src/app/(panel)/logs/LogTailer.tsx`

### `LogTailer`

- `ended`: the stream closed (agent restarted, unit refused). The box says so instead of sitting on its last line as if it were still live.
- `attempt`: bumped by Reconnect to open the stream again.
- `atBottom` (ref): new lines are followed only while the box is scrolled to its end, so reading back through a busy unit is not yanked down by every new line.

## `src/app/(panel)/mailboxes/CopyMailboxConfig.tsx`

### `CopyMailboxConfig`

The mail host in the copied config is `mail.<domain>`, derived from the mailbox's email address. The MX, DKIM and SPF setup the panel publishes points every mail domain at its own `mail.<domain>` A record (which resolves to the same VPS IP). It falls back to the panel host (`server`) if the email has no `@` part for some reason.

## `src/app/(panel)/mailboxes/EditMailboxRow.tsx`

### `EditMailboxRow`

The `password` field is controlled so "Generate" can fill it. It is shown as plain text on purpose: the operator is setting a password to hand to someone, not typing their own, and needs to read it. It is cleared once it is saved; the notice below shows it until then.

## `src/app/(panel)/mailboxes/ForwarderForm.tsx`

### `ForwarderForm`

- Adds a forwarder: an address (or the domain's catch-all) and where its mail goes. Only domains that receive mail here are offered: Postfix ignores a forwarder on any other domain.
- A refused forwarder keeps the fields, the catch-all box included (React's form reset unchecked it while the form still sent a catch-all); this is what `useFormActionState` with its form ref is for.
- `domain`: the domain list can change under the mounted form: the first mailbox brings the first domain (while `picked` is still `""`). A picked domain that is gone falls back to the first one, as the `<select>` shows it.
- A forwarder that went in (`state.ok`) clears the form for the next one.

## `src/app/(panel)/mailboxes/MailServerInfo.tsx`

### `MailServerInfo`

`mailIp` is `null` when the agent could not say; the outgoing-protocol line is left out then.

### `OutgoingProtocol`

One line: which protocol outgoing mail uses, and where to change it. When IPv6 has not passed its check yet, outgoing mail is IPv4 only, whatever is chosen ("Outgoing mail goes out over IPv4 only; IPv6 is not switched on yet.").

## `src/app/(panel)/mailboxes/MailboxActions.tsx`

### `WebmailOff`

Why webmail cannot open yet: `"install"` (Roundcube is not installed) or `"domain"` (it has no public domain). `null` when a domain proxies to it.

### `MailboxActions`

- The mobile-only kebab and centered action modal for one mailbox row. Desktop already has all the per-row controls spread across cells (Copy config, Open mailbox, Edit, Delete). On phones those collapse into a single 3-dot button rendered here, which opens a centered modal with the same four actions plus a Close button. Edit and Delete swap the modal body to their own sub-views so the whole flow stays inside one dialog.
- Visibility is owned by CSS: the wrapper `.mobileKebab` is `display: none` above 768px, so this component is invisible on desktop.
- The edit form state is driven by React's `useActionState` (through the `useFormActionState` wrapper in `lib/useFormActionState.ts`) so the form posts naturally; `editPassword` is controlled so "Generate" can fill it in.
- Delete uses a typed confirm: the user must type the email (`deleteTyped === email`).
- After a successful edit: a quota-only change closes the modal and refreshes the row. A password change keeps the dialog open so the operator can copy the generated password from the notice; closing happens on their explicit click. The password field itself is cleared.
- `onDeleteConfirm`: a refusal stays in the dialog (shown as `deleteError`) instead of closing it as if done.
- The dialogs are portaled: the table card's `backdrop-filter` would trap their fixed positioning inside the table, under the cards below it.

## `src/app/(panel)/mailboxes/MailboxForm.tsx`

### `MailboxForm`

- `note`: what the agent said about the mail records when the domain was set up for mail (a record that was left alone). It is shown under the password.
- A refused mailbox keeps every field. A created one clears the password and quota; the username and the domain picker keep their values.
- Username gets its own row so the domain `<select>`'s open dropdown can lay out naturally without bleeding into a sibling cell. The inner flex uses `min-width: 0` + `flex: 1` on the children so the longest domain name does not push the layout wider than the row.

## `src/app/(panel)/mailboxes/MailboxTable.tsx`

### `MailboxRow`

One mailbox row, pre-rendered on the server. `cells` holds the finished React nodes (including the bound server actions for edit and delete), so this client component only decides which rows to show; it never re-derives mailbox data.

### `MailboxTable`

`active`: deleting the last mailbox of a domain drops that domain from the chip list. The active filter is derived instead of stored, so it falls back to `"all"` rather than stranding the user on an empty table with no chip to click back to.

## `src/app/(panel)/mailboxes/TrackDelivery.tsx`

### `when`

journalctl short-iso (`2026-10-11T14:11:03+0200`) shown as `"2026-10-11 14:11:03"`.

### `TrackDelivery`

- Track delivery: searches Postfix's log for mail to or from one address and shows what happened to each message. Read-only.
- Both fields are controlled, so the searched address and period stay: React resets a form after its action runs, and the hook's form ref puts the Period picker back on the picked value instead of the first option.

## `src/app/(panel)/mailboxes/mailboxes.module.css`

- `.webmailNotice`: shown above the table while Roundcube cannot be opened: what is missing, plus a link to the page that fixes it. Same colours as the networks page's `.warnBox`.
- `.webmailOff`: the per-row webmail icon while it cannot open: the same box as the `btnGhost` link it stands in for, dimmed and not a link.
- `.trackForm`: Track delivery's address + period + button on one row, wrapping on phones.
- Mobile responsive block (`.desktopActions`, `.mobileQuota`, `.mobileKebab`, `.kebab` and the `@media (max-width: 768px)` rules): above 768px the table renders 4 columns (Email, Quota, Copy, Actions) exactly like before. Below 768px the Quota and Copy columns disappear, the inline desktop action buttons hide, and the email cell grows a stacked quota line. A single 3-dot kebab in the actions cell opens a centered modal with the four actions.
- `.mailboxTable th/td:nth-child(n)`: the Table cells need column-hiding on mobile. The `.mailboxTable` class is applied to a wrapper around the Table component so its rendered `<th>`/`<td>` can be reached by index. Columns: 1=Email, 2=Quota, 3=Copy, 4=Actions. The base rule for columns 2 and 3 is empty on purpose: they are visible by default.
- `.mailboxTable { position: relative; z-index: 1 }`: the table card's `backdrop-filter` makes it a stacking context, so the Edit popover of the last rows, which hangs below the table, was painted over by the Forwarders card after it. This lifts the whole table above the cards below.
- On phones, `.mailboxTable th/td:nth-child(4)` gets `width: 48px !important` to override the 200px inline width on the actions `<th>`, so the email column gets the full remaining row width and the kebab sits flush at the right edge.
- On phones, `.editPanel { display: none }`: pops the edit panel out of the per-row absolute positioning so the desktop `<details>` Edit popover does not accidentally surface. The desktop-only inline buttons are already hidden by `.desktopActions`; this is belt and braces.
- `.domainFilter` (domain filter chips): sits between the "Add mailbox" form and the table. Hidden entirely by `MailboxTable` when only one domain has mailboxes (nothing to filter).
- `.pwRow`: password field + Generate button on one line (Edit popover, mobile edit view). The input takes the remaining width; the button never wraps.

## `src/app/(panel)/mailboxes/page.tsx`

### `MailboxesPage`

- Checks the session itself (see the note at the top).
- Mailboxes, forwarders and mail domains that cannot be read are said so in their place, never shown as none.
- `agent.mail.ipSettings()` is only for one line in the connection card (`MailServerInfo`); it is left out (`null`) when it fails.
- Per-mailbox usage is probed in parallel. Raw bytes are kept so the UI can render sub-MB precision; otherwise small mailboxes always show "0 MB" because the agent ceiling-rounds `usage_mb` to whole MB.
- Webmail: Roundcube runs on `127.0.0.1:<port>` (the recipe's `default_port`, falling back to `8082`) and is reached publicly through whatever site the operator mapped to that port (for example `webmail.<panel-host>`; the page looks for a `sites` row with `mode = 'port'` and that `upstream_port`). Without one the per-row icon stays visible but off, and a notice above the table says what is missing.
- `webmailOff`: an unreachable agent leaves `roundcube` unknown; the page then asks for the domain (`"domain"`), the one missing piece the panel can see for itself. `"install"` only when the agent says Roundcube is not installed.
- `usedMbCeil`: usage is ceiling-rounded for the edit form's `min={current_usage + 1}` so the HTML number input gets a clean integer (for example 0.4 MB used -> min=1).

## `src/app/(panel)/networks/ActionButton.tsx`

### `ActionDialogs`

The page's confirm popup for Remove / Leave / Delete network. It lives at page level and renders into `<body>`: the network cards blur their background (`backdrop-filter`), which traps a fixed-position popup inside the card, and after Leave or Delete the card is gone while the popup may still have something to say (for example that the owner could not be told).

### `ActionButton`

A danger button that asks through the page's popup (`ActionDialogs`) before it acts.

## `src/app/(panel)/networks/AutoRefresh.tsx`

### `AutoRefresh`

Re-reads the page (`router.refresh()`) on the heartbeat's pace (`everyMs`) while the tab is visible. It does not count as activity, so the session still times out when idle.

## `src/app/(panel)/networks/CreateNetworkForm.tsx`

### `CreateNetworkForm`

`onDone` is called after the network was created (it shows up below).

## `src/app/(panel)/networks/InviteButton.tsx`

### `InviteButton`

Makes a one-time join code and shows it once. Only a hash of it is kept.

## `src/app/(panel)/networks/JoinNetworkForm.tsx`

### `JoinNetworkForm`

- Paste a join code, see where it leads (the network, its owner's address and key fingerprint), then join. Nothing leaves this server before Join.
- `onDone` is called after joining (the network shows up below).

## `src/app/(panel)/networks/NetworkSetup.tsx`

### `NetworkSetup`

Create / Join as two buttons above the networks; the one clicked opens its form below them.

## `src/app/(panel)/networks/NodeNameForm.tsx`

### `NodeNameForm`

The name the other servers see. It saves by itself a moment after typing stops, and when the field loses focus. Empty goes back to the host name.

## `src/app/(panel)/networks/networks.module.css`

`.rowActions` lays out "Transfer to…" and Remove in a member row ([panel-transfer.md](panel-transfer.md)).

- `.serverCard`: this server's address + fingerprint beside the name field, one under the other when the card is too narrow for both. The switch is by the card's width, not the window's, because the sidebar takes its share.
- `.setup`: Create / Join, two buttons above the networks, the open one's form in a panel under them.
- `.setupGhost`: padding `8px 14px`, the same height as the primary button next to it.
- `.dialogActions`: the confirm popup's own Close row, shown after an action reported something.
- `.latency`: the latency cell: the round trip, and the server's location under it.

## `src/app/(panel)/networks/page.tsx`

Server transfer: the Incoming and Outgoing transfer lists and a "Transfer to…" link on each other member's row (`.rowActions`); see [panel-transfer.md](panel-transfer.md).

### `memberRow`

The latency cell shows the location under the latency, from the IP the server's address resolves to.

### `NetworkCard`

The line under the name counts the other servers. While every one is still `waiting` it says "Checking N other servers…" rather than "0 of N online"; once some are known it says "X of N other servers online, Y still being checked." The `waiting` badge reads "checking…".

### `NetworksPage`

Checks the session itself (see the note at the top).

## `src/app/(panel)/notifications/EmailFromForm.tsx`

### `EmailFromForm`

- Which mailbox notification email is sent as. Only an existing mailbox can be picked: its domain's SPF and DKIM cover the message and bounces land in it. Until one is saved the agent falls back to the server's own name, which has neither, so the form says so.
- `mailboxes` is `null` when the agent could not list them.
- The `<select>` is keyed on the saved value (`key={chosen}`): React's form reset after Save would otherwise snap it back to the value it mounted with.

## `src/app/(panel)/notifications/NotificationForm.tsx`

### `NotificationForm`

- A refused add keeps the fields; an added one clears them, while the channel stays on the last pick.
- "Human2Human agent" (channel `agent`) takes a webhook address and its secret.
- The `log_lines` checkbox is keyed on the channel: switching the channel starts it from off again.

## `src/app/(panel)/notifications/TestButton.tsx`

### `TestButton`

Sends a test message through one channel and shows whether it went out. `sentLabel` replaces "Sent" (email only reaches the local Postfix here). `children` (the row's other buttons) sit beside it, and the result goes on its own line below so a long answer does not squeeze them.

## `src/app/(panel)/notifications/page.tsx`

### `shortTime`

An agent timestamp (RFC 3339) the way the messages show it.

### `LastDelivery`

The last delivery to a channel, as the agent recorded it ("Nothing sent yet" when there was none).

### `NotificationsPage`

- Admins only: a webhook URL is a credential (whoever has it can post to the channel), and the rows carry the Telegram bot tokens, so like the logs this page is not for other roles.
- `rowKey={(_r, i) => rows[i].id}`: each row's Send test keeps its answer; keyed by channel id so the answer stays on its row when a channel is added above or removed.
- Remove asks first (`ConfirmDeleteButton`), and says for Telegram that the bot token goes too, and for an agent the secret and the waiting messages.
- A Telegram row shows "via bot <id>" from `r.secret.split(":")[0]`: the part before `:` is the bot's public ID, not the secret.

## `src/app/(panel)/redirects/EditRedirectRow.tsx`

### `RedirectSummary`

Plain data for one rule: a subset of `lib/redirects`' `RedirectRow` that is safe to hand to a client component.

## `src/app/(panel)/redirects/RedirectForm.tsx`

### `RedirectForm`

- Defaults are the whole-domain case (source `/` + prefix match), which is what most people come here for. After a successful add the source goes back to `/` and the target clears; domain, match and type stay put since the operator usually adds several rules for one site in a row.
- React 19 resets a form after its action, which put the Domain and Type pickers back on the first domain and 301 (after an error too): the next rule went to the first domain unless the operator noticed. The reset is cancelled (a `reset` listener on `formRef` calls `preventDefault`); the effect above clears what should be cleared.

## `src/app/(panel)/redirects/page.tsx`

### `RedirectsPage`

- Checks the session itself (see the note at the top).
- Only vhosts the panel wrote can carry redirect rules: the Sites tab's `site-<domain>` files and app vhosts with the `# vps-app:` marker. The panel host and hand-written vhosts are left alone (the agent enforces this too). If the agent is down the stored rules still render, just without the "vhost missing" hint since the page cannot tell (`agentReachable`).

## `src/app/(panel)/redirects/redirects.module.css`

- `.stack`: domain + "vhost missing" badge, or path + "and everything under it", stacked in one cell.
- `.editDetails`: the same `<details>` popover as the mailboxes Edit control. The row stays in place and the form drops down under the button, right-aligned so it never runs off the table's edge.

## `src/app/(panel)/server-snapshots/ServerSnapshots.tsx`

### `ServerSnapshots`

- The Server snapshots page: makes one encrypted file of the whole server, lists the files, links, downloads and deletes them, and on a freshly installed panel imports one.
- `fresh`: this panel hosts nothing yet, so Import is offered (only then can it run). `unread`: the list could not be read. While an import runs, the row buttons are off, so its log stays on screen.
- A snapshot's Import button shows when `fresh || s.import_unfinished`: an unfinished import is offered even though the panel no longer looks fresh, because its first steps put apps and sites in.

### `CreateSnapshot`

`copy` (the passphrase): plain http (a fresh install before its certificate) has no clipboard API, so on failure the passphrase is shown (`setShow(true)`) so it can be copied by hand.

### `LinkPanel`

One-time links another server pulls this snapshot with. `copy`: plain http has no clipboard API, so on failure the `#snapshot-link` field is selected instead.

### `PullSnapshot`

On the new server: fetches a snapshot from the old one's link.

### `ImportPanel`

- Imports a snapshot: THIS server takes over everything the snapshot's server hosted, its panel logins included. Only on a freshly installed panel (the agent's checks refuse anything else).
- On success the agent restarts the panel a few seconds after; the page sends the browser to `/login` after `15000` ms, and the old server's logins are the ones that work from then on. On failure it only refreshes.

## `src/app/(panel)/server-snapshots/page.tsx`

### `panelIsFresh`

True while this panel hosts nothing yet: the only time an import can run. The agent checks it properly before importing; this only decides whether the Import buttons are shown.

### Page component

Checks the session itself (see the note at the top).

## `src/app/(panel)/services/ServicesView.tsx`

### `ServicesView`

Both tables (Core stack and All services) give every column an explicit width (Unit `260px`, Status `120px`, Description `300px`, actions `180px`) so the table has a real intrinsic width (about 860px) and triggers horizontal scroll inside `Table.wrap` on mobile. Without these, unit and description collapse to fit the viewport and the action buttons get squeezed past readability.

## `src/app/(panel)/services/page.tsx`

Checks the session itself (see the note at the top).

## `src/app/(panel)/settings/AdminEmailForm.tsx`

### `AdminEmailForm`

On success the action has revoked the current session: the cookies are gone, so any client navigation would land on `/login` anyway. The form pushes there explicitly so the user gets the "log in with your new email" affordance immediately instead of clicking around the stale UI.

## `src/app/(panel)/settings/ChangePasswordForm.tsx`

### `ChangePasswordForm`

After a successful submit the form is reset and the visibility toggles (`showCurrent`, `showNext`) are reset too, so the next password is not left sitting in plaintext on screen for shoulder-surfers.

## `src/app/(panel)/settings/HostnameForm.tsx`

### `HostnameForm`

- Settings > Server > Server hostname. `panelHost` (null in IP-only mode) is offered as a one-click value, since most servers use the same name for both.
- `needsSave`: saving the same name still helps when cloud-init would reset it (`status.cloud_init && !status.preserved`), or when the running name is not the saved one.

## `src/app/(panel)/settings/Ipv6Form.tsx`

### `Ipv6Form`

- Settings > DNS & SSL > IPv6: which address domains with IPv6 on publish (`""` = automatic), and whether new domains get IPv6. Only what was changed is sent, so saving the default for new domains does not touch the address.
- `seq`: only the newest request may set the outcome.
- `seen`: a save re-renders the page with the stored values but keeps this instance, so the form follows them when they change.
- `submit`: the outcome is set inside the transition too, so the message and the re-rendered page show together.
- `touched`: on any edit, a message about the earlier choice no longer applies (the sequence is bumped and the outcome cleared).
- `options`: the stored address, when it is not on an interface any more, is still listed so the form shows what is stored.
- `moving`: records move only when the address changes and some domain has IPv6 on (`status.domains_on > 0`).

## `src/app/(panel)/settings/Ipv6Section.tsx`

### `loadIpv6Status`

Returns the status, or why it could not be read: no made-up defaults, or the form would save them. An agent older than this setting answers with a bare 404 (no body); that becomes the error "the agent on this server does not have this setting yet. Update the panel."

### `Ipv6Section`

Settings > DNS & SSL > IPv6: the address domains publish, and the default for new domains. Each domain is switched on its own page.

### `InEffect`

The address in effect and where it comes from, or what to do without one.

## `src/app/(panel)/settings/MailIpCheckPanel.tsx`

### `MailIpCheckPanel`

"Check both protocols": the agent's live check of whether mail can be sent from each address (reverse DNS and so on). Slow, so it only runs on a click. Not a transition: a row Save elsewhere on the page must not wait for it.

## `src/app/(panel)/settings/MailIpDefaultForm.tsx`

### `MailIpDefaultForm`

- Settings > Mail: the server-wide protocol outgoing mail tries first. If the agent refuses IPv6 as not ready, its reason is shown with a "Use IPv6 anyway" button; only that button sends `force`.
- `seq`: only the newest request may set the outcome.
- `seen`: a save re-renders the page with the new value but keeps this instance, so the form follows it when it changes.
- `submit`: the outcome is set inside the transition too, so the message and the re-rendered page show together.
- `pick`: a confirmation or message about the other choice no longer applies.
- The Save button is enabled with an unchanged choice too (it reads "Save again"): saving again is how IPv6 is switched on once its check passes, as the notes under the form say.

## `src/app/(panel)/settings/MailIpDomains.tsx`

### `MailIpDomains`

Settings > Mail, per domain: which protocol mail from that domain goes out over, and a live check of its DNS records. One `<tbody>` per domain, keyed by name, so a row keeps its own state when the page re-renders after a save.

### `DomainRow`

- `seen`: after a save the page re-renders with the stored value; the row follows it.
- `submit`: the outcome is set inside the transition too, so the message and the re-rendered row show together.

## `src/app/(panel)/settings/MailIpSection.tsx`

### `loadMailIpSettings`

Returns the settings, or why they could not be read: no made-up defaults, or the form would save them. An agent older than this setting answers with a bare 404; that becomes "the agent on this server does not have this setting yet. Update the panel."

### `MailIpSection`

Settings > Mail: which IP protocol outgoing mail uses, server-wide and per domain.

## `src/app/(panel)/settings/NameserverPairForm.tsx`

### `NameserverPairForm`

The shared `dns.ns_pair` setting: one field per nameserver, saved as `"ns1,ns2"`.

## `src/app/(panel)/settings/PanelAutoUpdateForm.tsx`

The "Panel updates" switch on Settings > Panel (anchor `#panel-updates`). Flips at once and calls `setPanelAutoUpdateAction`, flipping back with the error on failure; disabled for non-admins. Under it, from `getPanelAutoUpdateStatus()`: the last automatic check in the panel timezone, its result and a link to the update task it started, or a line saying no check has run yet / updates are off. The switch and row are 44 px tall for touch.

## `src/app/(panel)/settings/PanelHostForm.tsx`

### `findParentManagedZone`

Mirror of `findParentManagedZone` in `src/server-actions/_dns_ensure.ts`. Duplicated here because `"use server"` modules cannot be imported into client components. Keep the two in sync.

### Props

- `managedZones`: PowerDNS zones already managed by this panel. Used to decide whether the "Also create parent zone" checkbox is relevant.
- `certStatus`: cert status for the current panel host (`null` in IP-only mode or when the lookup failed). When a cert exists, the form shows a "Valid · Nd" badge + expiry date and the action button reads "Renew" instead of "Issue cert" (Save still wins when the operator typed a different hostname).

### `PanelHostForm`

- `canSave`: the agent's `/system/panel-host` is idempotent; re-running it with the same hostname is the canonical "issue / re-issue the panel cert" path. So Save is enabled whenever there is a hostname (and nothing is running), not just when the value changed (`isIssueOnly = !dirty`). The button label adapts (Save / Issue cert / Renew) so the user knows which mode they are in.
- While the task runs, its state is also asked every 5 seconds next to the log stream; after three misses the dialog says that the connection was lost, that the work goes on, and where the panel may answer now.
- `onTaskComplete` (once per task): after a successful save task, `completeAction(trimmed)` is fire and forget; failures surface from the audit log if needed.
- The dialogs are portaled (`createPortal`): the settings card's `backdrop-filter` would trap their fixed positioning inside the card, under the next cards. There are four `ConfirmDialog`s: the Save confirmation (`phase.kind === "confirming"`, intent `save`), the Clear confirmation (intent `clear`), the live progress (`running` or `starting`) and the final state (`done`).

## `src/app/(panel)/settings/PrivacyLogsForm.tsx`

### `RETENTION_PART_IDS`

`["journal", "nginx_log_files"]`: the parts of the agent's privacy report that belong to the retention card (the logs card shows the others).

### `PrivacyLogsForm`

- Settings > Privacy > Website logs: whether the web server's access logs hold whole visitor addresses and query strings. One Save for both; under it, what the agent says the server really does.
- `seq`: only the newest request may set the outcome.
- `seen` (`"<logIp>|<logQuery>"`): a save re-renders the page with the stored values but keeps this instance, so the form follows them when they change.
- `submit`: the outcome is set inside the transition too, so the message and the re-rendered page show together.
- `changed`: a message about the earlier choice no longer applies.
- The Save button is enabled with unchanged choices too ("Save again"): saving again is how a part that is not in effect is applied once more.

## `src/app/(panel)/settings/PrivacyLookupsForm.tsx`

### `PrivacyLookupsForm`

- Settings > Privacy > Outside lookups: the server locations shown on My Networks.
- `seen`: a save re-renders the page with the stored value; the form follows it.

## `src/app/(panel)/settings/PrivacyRequest.tsx`

### `Erased`

What an erase did, with the titles (`labels`) the sources had when it was started.

### `PrivacyRequest`

- Settings > Privacy > Personal data request, admins only: search what the server and the panel hold about one email address or IP address, download the result, erase what can be erased, then search again.
- The value only ever travels in a server action's POST body: never in a link or the page address, which would put it into logs. The searches are not transitions: a Save elsewhere on the page must not wait for them.
- `partlyRead`: a source that was not read to its end and had no hit so far is "not fully searched", never "nothing"; it can still be picked for an erase.
- `seq`: only the newest request may show its result.
- `submit`: the list on screen is about the search before, so it goes (erase result and report cleared) while this one runs.
- `erase`: the list is from before the erase, so afterwards it searches again for what is left now.
- `download`: `incomplete` (from `report.agent_error`) is set when only part of the server could be searched. The file name has no address in it (`personal-data-request-<searched_at, with ":" and "T" as "-">.json`): file names show up in download lists.

## `src/app/(panel)/settings/PrivacyRetentionForm.tsx`

### `prunedText`

`"3 audit log entries, 1 sign-in record and 2 finished tasks"`, or `""`.

### `PrivacyRetentionForm`

- Settings > Privacy > Log retention: "Keep logs for N days" or no limit. A shorter time than the stored one deletes data, so it asks first and only then sends the save with `confirmed`.
- `seen`: a save re-renders the page with the stored value; the form follows it.
- `options`: a stored value that is none of the presets (set over MCP) stays selectable.
- `submit`: the outcome is set inside the transition too, so the message and the re-rendered page show together. On `needsConfirm` the stored value changed since this page was loaded, so it asks now (`setConfirming(true)`).
- The Save button is enabled with an unchanged choice too ("Save again"): saving again applies it once more.

## `src/app/(panel)/settings/PrivacySection.tsx`

### `PrivacyData`

- `settings`: as stored in `panel.db`; the panel reads these itself.
- `status`: what the agent says holds on the server, or why it could not be read.

### `PrivacySection`

Settings > Privacy: what the web server logs, how long logs are kept, the lookups that send addresses to outside services, and the search-and-erase tool for a request about one person. That last card holds personal data and is for admins: nothing of it is rendered for anyone else (`isAdmin`).

## `src/app/(panel)/settings/PrivacyStatus.tsx`

### `StatusOrError`

What the agent reports, or why it could not be read.

### `Value`

`check` asks the server again; the answer replaces `status`.

### `PrivacyStatusProvider`

Holds what the agent reports about the privacy settings for the cards of Settings > Privacy. It starts with what the page read; "Check again" asks once more without reloading the page. When the page re-renders (after a save), what it read then is the newest and takes over. `seq`: only the newest answer counts, and none that is older than the page (a new `initial` bumps the sequence).

### `pickParts`

The parts with these `ids`, or every part with none of `not`.

### `StatusUnavailable`

The status could not be read: why, and a way to try again.

### `PartList`

"What the server does now": for each part the agent reports, what the settings ask for, what holds, and, when the two differ, why. Words on the badge, so the state does not rest on its colour.

## `src/app/(panel)/settings/SettingsTabs.tsx`

### `SettingsTab`

`anchors`: element ids inside this tab, so `/settings#ssh-server` opens it.

### `SettingsTabs`

Groups the settings cards into tabs; `/ai-agent` (MCP) uses it too, with `label` for the tab list's aria-label. Everything is rendered on the server; this only decides which group is on screen, and keeps the choice in the URL (`?tab=...`) so a reload stays put. Links that point at one setting (`/settings#ssh-server` from the Users page) open the tab holding it and scroll to it. A `hashchange` on the same page does the same, so in-page links like `#mcp-keys` on `/ai-agent` switch tabs.

## `src/app/(panel)/settings/SshServerForm.tsx`

### `ROOT_LOGIN_RANK`

`no: 0`, `"forced-commands-only": 1`, `"prohibit-password": 2`, `yes: 3`. Higher = more permissive; used to warn when a change loosens root login (`looseningSecurity`).

### Props

- `loginOnly`: only the password and root-login controls (used by the setup wizard).
- `suggestPasswordAuth` / `suggestRootLogin`: start the controls at these values instead of the live ones; nothing changes until the operator saves.

### `SshServerForm`

- The form goes through `useFormActionState` (the hook with the form ref): React's reset after a save put the root-login picker on its first option ("Allowed") and the password switch back to its state at mount while the component still held the operator's choice, so the next save sent root login `"yes"` without anyone picking it.
- `dismissed` / `refusal`: the agent refused the change because nobody could log in afterwards (409). The form keeps every field as it was; only the confirmation button resends it with force. If it is cancelled, or any field changed after the refusal, the confirmation no longer applies.
- `seenPw` / `seenRoot`: after a save, `revalidatePath` re-renders with the new live values but keeps this component instance, so the form follows them when they change. Only on a change: syncing on mount would throw away a suggested value.
- `rootModes`: "Key only, forced commands" (`forced-commands-only`) is only offered when the server already uses it.
- Enter in a field submits with the form's first submit button, which is "Apply anyway" while a refusal is shown, so Enter in an input is intercepted then.
- Hidden inputs `current_port`, `current_idle_timeout_minutes`, `current_password_auth` and `current_permit_root_login` carry the live values, so the action sends sshd only what was changed.

### `ToggleRow`

Pill-style on/off toggle. It renders a real `<input type="checkbox">` behind the visual so HTML form submission still works (the form action picks up the checked state from `FormData`) and keyboard accessibility (Space to toggle, focus ring on the underlying input) is preserved.

## `src/app/(panel)/settings/SwapForm.tsx`

### `SIZES_MB`

Sizes offered, in MiB: `512, 1024, 2048, 3072, 4096, 6144, 8192, 12288, 16384, 24576, 32768, 49152, 65536`. The ones that do not fit on the disk are left out.

### `bytes`

Same rounding as the agent's log: the kernel counts a swap area one page short, so anything from `GIB - MIB` up is shown in GB with one decimal, below that in whole MB.

### `SwapForm`

- Settings > Server > Swap: what is in place, then a size and a swappiness picker. Saving starts an agent task whose log streams under the form; when it ends the page re-renders with the new live values.
- `save`: `formAction` is called inside `startTransition`, or `pending` never turns true and a second click starts a second change.
- `<Fields key=...>`: a finished change re-renders the page with the new live values; the key (`file_bytes|active|in_fstab|swappiness|leftover_bridge`) changes and resets the pickers to them.

### `Fields`

- `suggestedMb`: rule of thumb, as much swap as RAM, at least 2 GB and at most 8 GB (the first size in `SIZES_MB` at or above `min(8192, max(2048, ramMb))`, else 8192).
- The confirm dialog is portaled: the settings card's `backdrop-filter` would trap the dialog's fixed positioning inside the card.

### `describeChanges`

What saving would do, one sentence per change; empty = nothing to save.

## `src/app/(panel)/settings/TabTitleForm.module.css`

- `.browser`: a browser's tab strip and address bar, drawn with the panel's own tokens.
- `.active`: the active tab merges into the address bar below it.
- `.tab .icon { filter: none }`: the real favicon has no glow; `BoltMark`'s own class adds one, so it is removed here.
- `.blank`: a stand-in for another site's icon.

## `src/app/(panel)/settings/TabTitleForm.tsx`

### `TabTitleForm`

Settings > Appearance: the panel's name in browser tabs, with a mock tab that shows it next to the favicon. The favicon is the `BoltMark` in the theme's three accent shades; the mark here reads them from the same CSS variables, so it follows the theme form above, saved or only previewed.

## `src/app/(panel)/settings/ThemeForm.module.css`

- `.chip`: a miniature of the panel rather than a plain colour block: the accent gradient sitting on that theme's own card surface, over that theme's own border. The chrome is most of what a preset changes, so a bare accent swatch would hide the difference between the loud and the calm variants.
- `.picker` (`width: 42px`): the native colour picker is styled down to a plain square, because browsers render the default control at wildly different sizes and with a chrome border.
- `.swatchSaved` (`border-left: 2px solid var(--border-strong)`): saved themes share the built-in chip so the two grids read as one control; the left rail is the only thing marking them as yours.

## `src/app/(panel)/settings/ThemeForm.tsx`

### `applyTheme`

Writes a derived palette straight onto `<html>`, exactly as the root layout does.

### `Chip`

A miniature of the panel: that theme's accent gradient on that theme's own card surface, over its own border. The chrome is most of what a theme changes, so a bare accent chip would hide the difference between the loud and the calm ones. It is declared at module scope, not nested in `ThemeForm`: a component declared inside a render is a new type every time, which makes React unmount and rebuild the whole swatch grid on every keystroke and dial drag.

### `ThemeForm`

- `savedJson`: `value` is the raw settings row and may be anything (or the legacy bare hex). It is normalised before it reaches state, because the hidden field posts on the very first render, before any effect can correct it. The canonical STRING (`serializeThemeConfig(parseThemeConfig(value))`) is the memo that matters: React is allowed to discard a `useMemo` cache, which would hand back a fresh object for an unchanged `value`, and anything keyed on that object identity would then re-run and wipe the operator's half-dragged dials. A string compares by value, so the reset effect only fires when the server's theme genuinely changed.
- `accentText`: the hex field is allowed to hold mid-typing garbage without disturbing the preview, so it is tracked separately from the committed accent.
- `selectedId`: which SAVED theme the editor is currently working on. Tracked explicitly rather than inferred by comparing configs: the whole point of Update is that you have changed something, so a config match would make the button disappear exactly when it is wanted.
- `cleanName = normalizeThemeName(name)`: exactly what the server will store, so the success notice and the Rename-enabled check cannot disagree with the name that lands in the DB.
- Dangling-selection effect: a theme deleted in another tab must not leave a dangling selection (`selectedId` not in `savedThemes` is cleared).
- `runLib`: everything after the `await` needs its OWN `startTransition`. React restores the transition context when `useTransition`'s callback suspends, so a bare state set there would be a default-lane update and would commit BEFORE the router's revalidated props, handing the dangling-selection effect a `savedThemes` array that does not contain the id just selected, which it would then clear.
- Live preview effect: `applyTheme(cfg)` applies the same tokens the server would have injected to the live document, so the whole panel (sidebar, topbar, tables) repaints.
- `savedRef` and its effect: re-sync to the server's value after a save revalidates this page, and drop any unsaved preview if the operator navigates away instead of saving.
- `pickPreset`: a built-in is a fresh start. It drops hand-pinned shades (`overrides: {}`), otherwise the swatch you clicked is not the theme you get, and it drops the saved-theme selection so Update / Rename / Delete stop pointing at something else.
- `pickSaved`: unlike a built-in, a saved theme restores its pinned shades too; they are part of what was saved.
- Built-in swatches: each shows the DERIVED palette (`deriveTheme(p.config)`), not the raw preset colour, so the swatch is exactly what clicking it produces. A built-in only reads as selected while no saved theme is loaded, so the two groups can never both light up.
- The "save as" name input's Enter: this form has a submit button, so Enter there would otherwise trigger implicit submission and APPLY the theme, the opposite of what someone typing a name into "save as" is asking for. It is prevented and runs the save-as instead (when not busy and the name is non-empty).
- The `<input type="color">` is seeded with the operator's OWN accent, not the derived one. Whatever it returns is stored as the base accent and gets the dials applied to it, so showing the derived colour there would re-open the picker on an already-dialled-down value and apply vividness a second time, each nudge walking the accent toward grey. The derived result is on show in the preview, the preset chips, and the "renders as" line below the picker.

## `src/app/(panel)/settings/TimezoneForm.tsx`

### `TimezoneForm`

- The zone itself is picked with `TimezonePicker`; the server still validates whatever arrives via `Intl`.
- `browserTz`: read once on mount from `Intl.DateTimeFormat().resolvedOptions().timeZone`. Some old browsers do not expose `.timeZone`; that is fine, the value is left `null` (the error is swallowed on purpose).
- The local `tz` state is synced with the server's saved `value` after `revalidatePath`; otherwise the picker stays on whatever the user chose last, including a value that the server rejected.

## `src/app/(panel)/settings/TimezonePicker.module.css`

Settings > Panel > timezone dropdown. Colours come from the theme variables only.

- `.popover` uses `--bg-elev-solid`, not `--bg-elev`, so the rows under it never show through. `[data-up]` flips it above the trigger.
- `.list` caps at `min(300px, 45vh)` so the popup fits a phone screen whichever way it opens.
- `.option[aria-selected="true"]`: the saved zone gets an inset accent rail; `[data-active]` (keyboard / hover position) gets the tinted background, so the two can be told apart when they differ.

## `src/app/(panel)/settings/TimezonePicker.tsx`

### `FALLBACK_ZONES`

Used only when the browser has no `Intl.supportedValuesOf("timeZone")`.

### `allZoneNames`

Every zone the browser knows, sorted, with `UTC` pinned first (some engines leave it out of `supportedValuesOf`).

### `describe`

Builds one row: the `UTC+hh:mm` offset (from `longOffset`, with bare `GMT` shown as `UTC+00:00`), the long name ("Central European Standard Time"), the lowercase text that search matches against, and `offsetKeys`, every spelling of the offset an operator might type. Offsets are matched whole against those keys, so `+1` finds `+01:00` zones but not `+10:00`.

### `TimezonePicker`

- The zone list is built in an effect after mount, never during render: offsets and names come from the browser's ICU data, and computing them on the server could differ and break hydration.
- `dropUp`: measured when the popup opens. It opens upward only when there is under 380px below the trigger and more room above.
- The submitted value is a hidden `<input name>`, so the form and server action are unchanged.
- Search terms are ANDed. A term shaped like an offset (`+1`, `utc+5:30`, `gmt-03`) matches `offsetKeys`; a bare `utc` / `gmt` matches everything (every row is labelled UTC); anything else is a substring of the zone name (underscores and slashes read as spaces) or its long name.
- Enter in the search box is prevented so it picks the highlighted row instead of submitting the form. Escape closes and returns focus to the trigger; a mousedown outside closes without moving focus.
- Rows call `preventDefault` on mousedown so clicking one does not blur the search box before the click lands.
- A saved value that is not in the browser's list (an alias like `Asia/Calcutta`) still shows on the trigger, with its offset from `describe`.

## `src/app/(panel)/settings/ipv6.module.css`

Settings > DNS & SSL > IPv6. The choice cards, rows and notes are the Mail tab's (`mailIp.module.css`); this file only adds what that one does not have. Colours come from the theme variables only.

- `.state`: the address in effect, or what to do without one.
- `.address`: an address as a choice card's title; it must break anywhere on a phone.
- `.saveNote`: the sentence next to Save about records that move.

## `src/app/(panel)/settings/mailIp.module.css`

Settings > Mail > Outgoing mail: IPv4 or IPv6. Colours come from the theme variables only; `--warn` / `--ok` / `--danger` are the unthemed status colours. This file is also the base the IPv6 card (`domains/[domain]/ipv6Card.module.css`), `ipv6.module.css` and `privacy.module.css` reuse.

- `.spinner`: the spinner next to a running check, drawn as `PendingButton` draws it.
- `.families`: check results, IPv4 and IPv6 side by side, stacked on a phone.
- `.tableWrap`: the per-domain table, same look as the shared Table; on a phone each domain becomes a stacked block instead of a row that scrolls sideways.
- `.table tbody + tbody > tr:first-child > td`: one `<tbody>` per domain (its row plus the row with its results), so the border line goes between domains, not between a domain and its results.

## `src/app/(panel)/settings/mailIpParts.tsx`

### `STATUS`

Words on the badge (`ok` -> "ok", `warn` -> "warning", `fail` -> "problem"), so the status does not rest on its colour.

### `CheckList`

The agent's check items: a badge, the title, and its explanation ("Nothing was checked." when the list is empty).

### `hasProblems`

True when some check is not `ok`: the operator may want to know where to fix it.

### `ForceConfirm`

The agent refused a change with 409 (IPv6 not ready, a port the server needs, no way left to log in over SSH). It shows the agent's reason and lets the operator apply it anyway; nothing is sent with force until they click. The defaults are the mail IPv6 wording. Inside a `<form action>`, pass `submitName` instead of `onForce`: the button then submits the form with `<submitName>=1`, which the action reads as the confirmation.

## `src/app/(panel)/settings/page.tsx`

### `SettingsPage`

- Checks the session itself (see the note at the top).
- `theme`: `ThemeForm` parses this itself and tolerates anything, including the bare hex the setting held before the dials and per-shade pins existed.
- `sshConfig`: no made-up defaults on failure; a form showing guesses would save them.
- `panelHostName`: offered as the server hostname in one click; not in IP-only mode (`isIP(config.panelHost)`).
- `panelHostCertStatus`: cert status for the panel host so `PanelHostForm` can show "SSL · Nd" instead of just an "Issue cert" button when a cert already exists. The lookup is skipped in IP-only mode (no FQDN to query).
- The Privacy tab passes `isAdmin={session?.role === "admin"}`: the personal data request is for admins and is not rendered for anyone else.
- The Server tab ends with Reset server, rendered for admins only ([server-reset.md](server-reset.md)).

## `src/app/(panel)/settings/privacy.module.css`

Settings > Privacy. The choice cards, rows, notes and warning box are the Mail tab's (`mailIp.module.css`); this file only adds what that one does not have. Colours come from the theme variables only.

- `.parts`: "What the server does now", one row per part the agent reports.
- `.plain`: a fieldset that is only there to disable what is in it (no border).
- `.inline`: "Keep logs for" and its Save button on one line, wrapping on a phone.
- From `.kinds` on: the styles of the Personal data request card.
- `.pickList`: in the erase confirmation, a tick box per source that will be changed.

## `src/app/(panel)/ssh-keys/AddPublicKeyForm.tsx`

### `AddPublicKeyForm`

Paste an existing SSH public key and append it to a chosen Linux user's `authorized_keys`. This is the "I already have a key (laptop, yubikey, teammate): let them in as <user>" flow, distinct from Generate keypair, which mints a fresh server-side keypair. The user dropdown lists every Linux account with a real login shell, so a key can be assigned to root, the apps user, a freshly created developer account, or any operator account. Service users with `/usr/sbin/nologin` are filtered out at the page level: putting a key in their `authorized_keys` looks like it works but sshd refuses the session.

## `src/app/(panel)/ssh-keys/GenerateKeypairForm.tsx`

### `GenerateKeypairForm`

- `name` is controlled so keystrokes can be sanitized (`sanitize`): uppercase and spaces are stripped and invalid characters rejected before they even reach the server validator.
- `user` defaults to root first: the common reason to mint a key here is a private app repository, and app repositories are mirrored as root. A keypair made for another account puts its Host alias in that account's `~/.ssh/config`, where the deploy never looks. Falls back to the first user.
- After a keypair is generated, "Copy public key" under the key copies it (trimmed) and reads "Copied!" for `1500` ms. When `copyText` fails nothing changes; the key is on screen to copy by hand.

## `src/app/(panel)/ssh-keys/KeyActionsMenu.tsx`

### Props of `KeyActionsMenu`

- `keypairName`: `null` when there is no private-key file on disk for this row (paste-added keys, externally added keys, etc.). The modal then shows only the public half.
- `authorized`: `false` for a keypair in `~/.ssh` that is not in `authorized_keys`. Its public half is read-only here (`savePublic` edits `authorized_keys`), and deleting it means deleting its files.
- `deleteAction`'s third argument: the keypair name to also purge from disk (files + config Host block). Only ever passed when the row has a `keypairName` and the operator ticked the checkbox in the delete dialog.

### `KeyActionsMenu`

- `purgeFiles`: the opt-in "also delete the keypair files". Without it, removing a generated key leaves `~/.ssh/<name>` and `~/.ssh/<name>.pub` on disk and the name stays taken for future "Generate keypair" calls.
- The menu is portaled to `document.body` with `position: fixed`, because the key table scrolls sideways inside its card (`scrollX="content"`) and would clip it. `menuPosition` places it under the button, or above it when less than `MENU_ROOM_PX` (`110`) is left below. It closes on an outside click, ESC, a resize or any scroll (captured, so the table's own scroll counts), since a fixed menu would otherwise drift away from its row.
- `currentFp`: the current fingerprint can change after a public-key edit, so it is kept in state and later fetches and saves use the latest value, not the prop-frozen one. `onSavePublic` updates it from the save's returned `fingerprint`, so the next fetch or save resolves against the new line.
- `copyToClipboard`: when the copy fails nothing is marked copied; the operator can still select and copy by hand.
- View keypair: a single modal (`modal.kind === "viewKeypair"`) showing public + private as editable textareas, each with its own Save button. It is locked-dismiss so an accidental backdrop click or ESC does not throw away an in-progress edit; only the Close button at the bottom dismisses.
- The second dialog (`modal.kind === "confirmDelete"`) is the delete confirmation.

- A save or a removal after which nobody could log in over SSH comes back with `needsForce`: the reason is shown and the button becomes Save anyway / Remove anyway.

### `KeypairView`

- `onSavePublic`: `null` for a keypair that is not a login key; that section becomes read-only.
- `onSavePrivate`: `null` when there is no private file on disk; that section becomes read-only.
- The wrapper sets `text-align: left` so labels, key contents and metadata are not pulled anywhere odd by an inherited alignment further up the tree. Only the Close button row is explicitly `justify-content: flex-end`.

### `EditableKeySection`

- `onSave`: `null` renders the textarea read-only (no save button). Used when there is no underlying file to write back to (paste-imported public key, missing private file).
- Local state is reset when a new key is loaded (the modal re-opens with different content) so the dirty flag starts fresh.
- `onSaveClick`: on success the just-saved value becomes the new baseline, so the button greys back out until the next edit, and the "Saved" indicator auto-fades after `3000` ms.

## `src/app/(panel)/ssh-keys/SshFileButton.tsx`

### `SshFileButton`

- An inline "view + edit raw file" button. Used on the SSH keys page to give per-user access to `~/.ssh/authorized_keys` and `~/.ssh/config`. It opens a centered editable dialog (`lockDismiss`, so click-outside and ESC do not drop in-progress edits) with Save + Close at the bottom. Save flips from disabled to active when the content differs from what was loaded, and flips back to disabled and shows "Saved" after a successful write.
- `filePath`: a display-only path string, for example `"~/.ssh/authorized_keys"`.
- `label`: the button label.

- `seen`: the hash of the content that was loaded goes with the save. When the file changed meanwhile the save is refused and the file has to be opened again; that cannot be forced. A change that would shut SSH logins out is refused with Save anyway.

## `src/app/(panel)/ssh-keys/page.tsx`

### `ROOT_FALLBACK`

Always gives the operator at least root if the agent's `/system/users` probe fails (socket down, `/etc/passwd` unreadable), so the page still renders a usable surface instead of an empty one.

### `SshKeysPage`

- Checks the session itself (see the note at the top).
- `users`: every Linux account the agent surfaces (root + UID >= 33, minus the service blocklist), so a key can be assigned to any of them, not just the old hardcoded apps/root pair. On failure the page does not fail: it degrades to a root-only view, says so, and logs `ssh-keys: agent.system.users() failed:` so the failure is diagnosable in the panel's journal (`journalctl -u vps-panel`) instead of silently looking like "this host only has root".
- `lists`: each user's `authorized_keys` is pulled in parallel. A user whose keys cannot be read gets `keys: null`: the section says so instead of showing an empty table, and the reason is logged. A service account the agent refuses to look at (a 400: no usable home or name) has no login keys, so it counts as empty.
- `loginShellUsers`: the form dropdowns (Generate keypair, Add existing public key) only list accounts that can actually log in over SSH (shell not ending in `nologin` or `false`). Putting a key in a `/usr/sbin/nologin` user's `authorized_keys` is a footgun: it appears to "work" but sshd refuses the session because the login shell rejects it. The full `users` list is still used to render existing key tables for any account, including service users that already have rows in `authorized_keys`, so pre-existing assignments are not silently hidden. If filtering empties the list, it falls back to the unfiltered set so the operator still has something to pick.
- `isPrimary`: expanded by default is anything the operator is likely to manage: root, the apps runner, real human accounts (`is_human`), and any account that already has keys. Everything else (idle service accounts with no keys) is tucked into a collapsed "Other accounts" section so the page does not become a wall of empty tables, while still being reachable for assignment.

### `UserKeysSection`

- One user's `authorized_keys` block: a header (with home, sudo badge and the raw-file editor buttons) and a table of keys with per-row actions. The cells do not wrap and the table uses `scrollX="content"`, so on a phone the rows scroll sideways inside their card instead of running past the screen edge.
- `bare` drops the outer `.section` card so the block can be nested inside the collapsed "Other accounts" `<details>` without a card-in-card look.
- A row for a keypair in `~/.ssh` that is not in `authorized_keys` (a deploy key, say) shows its comment (or keypair name) with a "can't log in" badge: nothing here makes it a login key.
