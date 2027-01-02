# Panel pages reference, part 1

This is the per-file reference for `next.config.ts`, the sign-in pages and the first half of the panel pages under `src/app/(panel)/` (ai-agent, apps, audit, backups, cron, dashboard, databases, domains). It holds what the source comments of these files used to say before comments were removed from the source, anchored to the file and symbol each fact belongs to. `docs/INTERNALS.md` is the overview; read it first for how the pieces fit together.

## `next.config.ts`

Next.js configuration: security headers on every response and the build/runtime options.

### `securityHeaders`

- The `Content-Security-Policy` entry (value `contentSecurityPolicy()`) is the policy WITHOUT a nonce: it allows no inline script at all. It is what static files, the tab icon, the upload route and API answers get. For a page, `src/proxy.ts` replaces it with a policy that carries that response's nonce.

### `nextConfig`

- `output: "standalone"` is intentionally NOT set. Next.js 16's Turbopack bundler silently ignores it (no `.next/standalone/` is produced), and the panel is run via `next start` from the app root instead. Re-enable it only if/when the build switches back to `--webpack`.

## `src/app/(auth)/login/LoginForm.tsx`

The sign-in form (client component).

### `LoginForm`

- It uses `useFormActionState` (not plain `useActionState`) so that a refused sign-in keeps the email and the Remember me box as typed.

## `src/app/(auth)/login/page.tsx`

The `/login` page.

- `export const dynamic = "force-dynamic"`: the root layout reads the operator's accent from `panel.db` to build the palette. Without forcing dynamic rendering, `/login` would be prerendered at build time and keep serving whatever accent was set when the panel was last built.

## `src/app/(auth)/login/page.module.css`

Styles for the sign-in pages.

- `.shell`: `min-height: 100vh` is declared first as the fallback for browsers without `svh` support, then `min-height: 100svh` overrides it where supported (so the centered card fits the small viewport, not one that includes the mobile browser's address bar).
- `.input`: `font-size: 16px` is a deliberate minimum: anything smaller makes iOS Safari auto-zoom the page when the field is focused.

## `src/app/(auth)/totp/page.tsx`

The two-factor page (verify a code, or enroll).

### `TotpPage`

- `if (s.needsTotp && !row?.totp_enabled) redirect("/login")`: handles a session that still owes its code on an account whose two-factor has been switched off since (the agent's password reset clears it). There is no code to verify, and enrolling takes a full session, so this page could not be completed. The user is sent to sign in again; `/login` does not look at the old cookie, and signing in replaces it.
- `mode` is `"verify"` when `totp_enabled`, else `"enroll"`.

## `src/app/(panel)/ai-agent/ConnectionInfo.tsx`

### `ConnectionInfo`

The Connection tab on `/ai-agent`. Its key links are in-page `#mcp-keys` anchors that switch to the Keys tab. Shows whether MCP is enabled, the endpoint URL, the bearer token it is given (designed to show the active token when it is DB-managed; in practice the `<YOUR_MCP_TOKEN>` placeholder, see `token` below), and one-click copy buttons for the raw URL and a ready-to-paste Claude Desktop config snippet.

### `Props`

- `enabled`: whether a token is set (DB or env). When false, the endpoint returns 503 to clients and the card explains how to enable it.
- `endpoint`: fully-qualified URL of the MCP endpoint, e.g. `https://panel.example.com/api/mcp`.
- `token`: the bearer token to embed in the Claude Desktop config snippet. The prop contract as documented: the DB-stored plaintext when `source === "db"`; the literal string `<YOUR_MCP_TOKEN>` when `source === "env"` (`process.env` is never surfaced); `null` when MCP is disabled. Note: `ai-agent/page.tsx` today always passes the `<YOUR_MCP_TOKEN>` placeholder (or `null`), because the token is stored only as a hash (see that file).
- `tokenSource`: where the active token came from, used for the source pill.

### `copy`

- When `copyText` reports the text was not copied, nothing happens: the text is on screen for manual copy. On success the `copied` state shows for 1500 ms.

## `src/app/(panel)/ai-agent/McpCommands.module.css`

Styles for `McpCommandsForm`. Long commands wrap instead of being cut, so what is approved is always fully visible; while editing on a phone the input takes the whole row and the buttons go below it.

## `src/app/(panel)/ai-agent/McpCommandsForm.tsx`

The Commands tab of `/ai-agent`, anchor `#mcp-commands`: the commands AI agents may run. A switch at the top chooses Limited (the default) or No limit; No limit asks first, hides the list and says what it opens up. While limited: add at the top, Edit and Remove per row, and Reset to defaults (asks first, shown only when the list differs). Every change is saved at once by its server action; errors come from there. Autocorrect and capitalisation are off on the inputs because phones would change the command.

## `src/app/(panel)/ai-agent/McpKeys.module.css`

Styles for `McpKeysForm`: the key cards, the access-level segmented toggle, the per-page tool groups and the switch. The switch is a visually hidden `input[role=switch]` followed by a drawn track (`.switch`, `data-on`); keyboard focus on the input outlines the track. Tool rows are at least 44 px tall for touch, and a tool description is cut to one line with an ellipsis so narrow phones keep the switch in view.

## `src/app/(panel)/ai-agent/McpKeysForm.tsx`

The Keys tab of `/ai-agent` (the MCP page), anchor `#mcp-keys`; the older `#mcp-token` anchor opens it too. It used to live on Settings > Security.

### Props

- `keys`: every stored key's metadata (`listMcpKeys()`): name, scope, last four characters, turned-off tools, created and last-used times. Never a token.
- `groups`: the tools grouped by page, from `listToolsByPage()`, reduced to name, description and `readOnly`.
- `envFallbackAvailable`: whether `MCP_TOKEN` is set in `.env` (it is used only while no key exists).
- `maxNameLength`: `MAX_KEY_NAME` from `lib/mcpToken.ts`.

### `McpKeysForm`

- The top row creates a key from a name and an access level (full access is preselected). The new token, and the one from "New token" on a card, is shown once with Copy and Done; only its hash is stored.
- Each key is a card: name, access level, how many of the tools it can reach are on, the token's last four characters, creation date and when it was last used. "Edit" opens `KeyEditor`; one card is open at a time.
- Delete warns when it removes the last key (MCP turns off, or `MCP_TOKEN` takes over).

### `KeyEditor`

- Name, access level and one switch per tool, grouped by page in collapsed `<details>`. Every tool is on for a new key; turning one off adds it to the key's `disabledTools`. "All on" / "All off" act on every tool or on one page's tools.
- With read-only access, tools that change something are shown off and locked ("Needs full access"): the scope decides those, whatever the switches say. Their saved on/off state is kept, so switching back to full access restores it.
- Save sends the whole turned-off list with any changed name or scope, and is disabled until something changed.

## `src/app/(panel)/ai-agent/ToolPreview.tsx`

### `ToolPreview`

Collapsible per-page browser of every MCP tool the panel exposes. Each page is one `<details>` (collapsed by default); expanding it shows a table per tool with name, type, required/optional, and description.

### `typeDescription`

Produces a compact JSON-Schema-flavoured type description such as `array<{ key, value }>` or `integer (1024..65535)`.

## `src/app/(panel)/ai-agent/page.module.css`

Styles for `/ai-agent`, the MCP preview UI. It reuses the panel's common `src/components/page.module.css` for buttons, inputs, `.section` and `.code`; this file only adds the bits specific to the connection-info card (`.statusRow` and following) and the per-page tool tree (`.toolsSummary` and following, the tool catalog).

## `src/app/(panel)/ai-agent/page.tsx`

The `/ai-agent` page (title "MCP").

### `PreviewTool`

`Omit<Tool, "call">`: the Tool's `call` function is stripped before the registry is shipped to the client, because server actions/functions do not cross the RSC boundary. Dropping the now-unused property also makes the type line up with `ToolPreview`'s prop.

### `AiAgentPage`

- `await requireSession()` is checked here, not only in the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- The token is stored only as a hash, so the config snippet carries a placeholder: `token` is `"<YOUR_MCP_TOKEN>"` when `getMcpTokenInfo()` resolves, else `null`.
- The endpoint is `${scheme}://${host}/api/mcp`, with `host` = the server's domain, else its IP, else `<panel-host>`, and `scheme` `https` when `config.cookieSecure`.
- Four tabs through `SettingsTabs`: Connection (`ConnectionInfo`), Keys (`McpKeysForm`, anchors `#mcp-keys` and the old `#mcp-token`), Commands (`McpCommandsForm`, anchor `#mcp-commands`, with the names of the keys that can change the list over MCP: full access and at least one of `LIST_TOOLS` on) and Tools (`ToolPreview`). `keyGroups` is the tool list reduced to name, description and `readOnly` for `McpKeysForm`; `mcpKeys` is key metadata only (tokens are stored as hashes).

## `src/app/(panel)/apps/AppFolderSection.module.css`

- `.body`: the Table component carries its own padding, so only a thin gap (`padding: 6px 0 0 0`) is needed so the first row is not flush against the header divider.

## `src/app/(panel)/apps/AppFolderSection.tsx`

### `AppFolderSection`

Collapsible section for one bucket of apps (a named folder, or the virtual "Ungrouped" / "External" buckets). For named folders the header exposes inline rename and a styled delete confirmation dialog. Collapse state is persisted via `toggleCollapsedAction` so it survives a page refresh. Virtual buckets (`folder === null`) render only a static header without the mutation controls; collapse is local-only client state for them.

### `Props`

- `folder`: `null` for the virtual "Ungrouped" / "External" buckets; those have no folder row and no rename / delete / collapse-persist controls.
- `fallbackLabel`: overrides the bucket label when `folder` is null (e.g. "Ungrouped", "External apps"). Ignored when `folder` is non-null.
- `rows`: pre-built row data for the Table component. The page server component builds these so the cell-rendering logic is shared across buckets. `_key` (the app name) is the row's React key.
- `columns`: Table column metadata.
- `empty`: shown when this section has no apps.
- `renameAction`: bound action to rename this folder; null/absent when `folder` is null.
- `deleteAction`: bound action to delete this folder; null/absent when `folder` is null.
- `toggleCollapsedAction`: bound action to persist the collapsed flag; null/absent when `folder` is null.

### Collapse state (`persistedCollapsed`, `localCollapsed`, `onToggle`)

- Collapse is persisted for named folders (`folder.collapsed === 1`) and local-only for virtual buckets.
- A `useEffect` keeps `localCollapsed` in sync when a server revalidate changes the persisted value (e.g. another tab toggled it).
- `onToggle` flips optimistically and calls `toggleCollapsedAction` fire-and-forget; the `revalidatePath` inside the action eventually re-renders with the authoritative value. If the server rejects, the optimistic flip is rolled back to `persistedCollapsed`.

### Rows table

- The `Table` rows are keyed by app name, not position: moving or deleting an app shifts the rows below, and index keys handed one app's checked update status (or an open comment editor) to the next app.

## `src/app/(panel)/apps/appName.ts`

`APP_NAME_PATTERN` and `isAppName`: the agent's rule for an app name, one place for the forms, the actions and the MCP tools. `isPanelAppFolder`: a folder inside `/srv/apps`, the only ones the panel deletes with an app.

## `src/app/(panel)/apps/envText.ts`

An app's env as text and back: `envText`, `readEnvText` (a line that is not `NAME=value` stops the save and is named by its number; the value is kept exactly) and `sameEnvText`.

## `src/app/(panel)/apps/repoUrl.ts`

`withoutLogin`: a repository URL without the user name and token in it, for everyone who is not an admin.

## `src/app/(panel)/apps/apps.test.ts`

`node:test` over the three files above.

## `src/app/(panel)/apps/AutoUpdateCheckToggle.tsx`

### `AutoUpdateCheckToggle`

Controls whether `/apps` runs a `git fetch` per panel-managed app on every page load. On = the Git column is populated automatically (costs one round trip per app). Off = the column stays idle and each row gets a "Check" button (`CheckStatusCell`) that fetches on demand and updates if the app is behind.

- It covers the operator's own (panel-managed) apps ONLY. Quick-install apps with a registry probe carry their own toggle in their card's settings popup (currently n8n), so this switch never gates a Docker Hub call.
- Optimistic: the switch flips immediately, then the server action persists and its `revalidatePath("/apps")` re-renders the list in the new mode via the action response itself. There is deliberately no extra `router.refresh()`, which would run the whole page's git fetches (and the n8n registry probe) a second time.
- On failure of `action(next)` the switch reverts (`setOn(!next)`).

## `src/app/(panel)/apps/CheckStatusCell.tsx`

### `CheckStatusCell`

The Updates cell when the page-load auto-check is off: a Check button that asks about this one app (git fetch, or the registry for an image app) and then shows the badge the auto-check would have shown (`GitStatusBadge` or `ImageStatusBadge`), update popover included. Checking changes nothing on the server; updating stays a separate click.

- `imageApp`: a Docker app pulled from a registry; there is no checkout, so the registry is asked (`refreshImageAction`).
- `docker`: a Docker app built from Git (an update runs `docker build`).

## `src/app/(panel)/apps/CommentCell.tsx`

### `CommentCell`

The editable Comment cell on `/apps` (max length `MAX_LEN = 200`). Click (or Enter on the focused cell) to edit; Enter or leaving the field saves, Escape cancels. The new text shows at once and goes back to the old one if the save fails (the error becomes the cell's tooltip). An empty comment clears it.

- `shown`: what the cell displays, i.e. the saved comment or the one currently being saved.
- `lastServer`: a refresh brings the stored comment (changed from another tab or by another user); when the `comment` prop differs from `lastServer` and no save is pending, `shown` is reset to it during render.

## `src/app/(panel)/apps/DeployMethodButton.tsx`

### `DeployMethodButton`

The "Deploy app" entrypoint on `/apps`. A click opens a centered modal with two source-method cards: GitHub Pull (`/apps/new?method=github`, a Node app) and Docker (`/apps/new?method=docker`, an image from a registry).

- The open-modal `useEffect` does a body scroll lock plus ESC handling, matching the rest of the panel's dialogs. Backdrop click closes, the X button closes, ESC closes.

### `GitHubLogo`

The official GitHub Octocat mark, simplified. It is the public-domain shape used widely in service-picker UIs; the GitHub logo is a registered trademark, and this rendering matches GitHub's published brand guidelines for a monochrome "mark" usage at this size.

### `DockerLogo`

The Docker moby whale silhouette, simplified outline. Same brand-guidelines argument as `GitHubLogo`: it is the standard monochrome mark Docker publishes for app integrators.

## `src/app/(panel)/apps/GitStatusBadge.tsx`

### `GitStatusBadge`

Renders the per-app git-status badge used in the Git/Updates column on `/apps`. For actionable states (behind / diverged / error) the badge is a button that opens a small popover mirroring the panel's UpdateButton: details on the left, an "Update + restart" primary on the right. Clicking the primary fires `updateAction`, which spawns an agent task; on success the operator is redirected to `/tasks/<id>` to watch the live log. After a failed fetch the primary is "Retry fetch" instead, which re-runs the check for this app only and shows the new result in place. For non-actionable states (up to date / no git / external / unknown) the badge stays inert, matching the earlier read-only behaviour.

### `Props`

- `updateAction`: server action that triggers pull + reinstall + restart on the agent.
- `refreshAction`: server action that runs this app's git fetch comparison again.
- `docker`: a Docker app built from Git; an update runs `docker build`, not npm.

### `POP_WIDTH`

`300`: the desktop popover width, fixed whatever it shows. A failed fetch's error text used to stretch the popover across the whole screen.

### `isInert`

True when there is nothing to act on (no repo, or no error and `behind === 0`): no popover, the badge is inert. Also used after a retry: if the retried status is inert ("Up to date now: the badge says so, nothing left to open") the popover closes.

### State

- `retried`: a retried or rechecked status, kept only while the page still shows the status it replaced (`retried.base === status`); a page refresh brings a newer one from the server, which wins. `live` is the status actually rendered.
- `pos`: viewport-anchored position computed from the trigger's bounding rect. The portaled popover uses `position: fixed`; that combined with body-level mounting escapes the `Table.wrap` stacking context (which `backdrop-filter` creates as a containing block, trapping anything positioned inside it even with a high z-index).
- `isMobile`: phone versus desktop mode. On phone the anchored position is ignored and a fully centered modal with a backdrop is rendered, so the popup is reachable and fully visible: the trigger button is often at the bottom of the screen or inside a horizontally scrolled table, where anchoring would put the popup off screen.

### Effects

- Mobile detection tracks the same `(max-width: 768px)` breakpoint everything else in the panel uses, and listens for changes so a desktop to phone resize (DevTools) reconfigures an open popup correctly.
- Anchoring (`useLayoutEffect`, desktop only; mobile is viewport-centered): the popover goes under the badge, or above it when it would run past the bottom of the window and there is more room above (`height + 14 > roomBelow && r.top > roomBelow`). A failed fetch's error makes it tall, and scrolling the page to reach it would close it. The effect runs after every render while open, so new content (a retry) re-places it; the state only changes when the position does. A resize listener bumps a counter to re-render and re-place it too. `right` is at least 8 px; the gap to the badge is 6 px.
- Outside click (on neither the trigger nor the portaled body) closes the popover. Desktop additionally closes on any scroll, because the popover is anchored to the trigger and tracking through a `backdrop-filter`'d container is fragile; a scroll inside the popover itself (the error text scrolls) is ignored, as it is not the page. Mobile is a centered modal that owns the screen, so body scroll is locked instead and there is nothing to close on.
- Mobile only: background scroll is locked (`document.body.style.overflow = "hidden"`, restored on close) while the centered modal is open, so the operator cannot accidentally scroll the apps list behind the backdrop. The desktop popover is anchored and small enough that the page can stay interactive, so there is no lock there.
- ESC closes in both modes: keyboard users on desktop expect it, and so do hardware-keyboard tablets on mobile.

### Render branches

- Inert states (no popover): external app or no status renders a muted dash; no repo renders a "no git" pill (title "source_dir is not a git checkout").
- Up to date (no error, `behind === 0`, `ahead === 0`): a green pill with a small `RecheckButton` beside it that runs `refreshAction` again for this app only; the new result replaces the badge in place (same `retried` state as Retry fetch), so a push made since the page loaded shows up as "N behind" without reloading the page. A failed recheck turns the icon red and puts the error in its tooltip.
- Ahead only (local has unpushed commits, no upstream changes to pull): the update flow would do `git pull --ff-only`, which is a no-op here, so no button is offered; the badge only informs.
- Everything else is actionable (clickable badge plus popover).
- Mobile popover style: a centered modal. `width: calc(100vw - 24px)` gives a 12 px gutter each side; `maxWidth: 420` caps it on tablets where `(max-width: 768px)` still applies but the screen is wider than a phone. `maxHeight: calc(100dvh - 24px)` makes the popup fit inside iOS Safari's visible viewport (the vh-includes-address-bar issue).
- Desktop popover style: `top` and `bottom` are set to `"auto"` rather than left out, because `.updatePop` sets its own `top`, which combined with a `bottom` would squeeze the popover.

## `src/app/(panel)/apps/ImageStatusBadge.tsx`

### `ImageStatusBadge`

The Updates cell of a Docker app on `/apps`: whether the registry has a newer build of its image tag. "Update" pulls it and moves the app onto it (rolled back if it does not come up), then opens the task log.

- `status`: `undefined` when the check failed outright.
- `refreshAction`: asks the registry again for this app only. Used by the `RecheckButton` next to "up to date"; the result replaces the badge in place while the page still shows the status it replaced (`rechecked.base === status`), the same rule as `GitStatusBadge`'s `retried`.

## `src/app/(panel)/apps/MoveToFolderButton.tsx`

### `MoveToFolderButton`

Compact per-row "move to folder" picker. Renders as a tiny folder-icon button; clicking opens a popover with a radio-style list of every folder (plus a "No folder" item). Picking an item calls the bound server action and refreshes the route so the row jumps into its new bucket. It is intentionally small so it fits alongside the existing Open link in the actions cell without bloating the row height.

- `moveAction` (prop): bound action that takes `folderId | null` and updates `apps.folder_id`.
- `pos`: the popover is portaled and `position: fixed`, for the same reason as in `GitStatusBadge`: `Table.wrap`'s `backdrop-filter` creates a containing block that traps even fixed-positioned descendants, and clipping via `overflow: auto` hides the popover when scrolling inside the card. It is placed 6 px under the trigger, `right` at least 8 px; above the trigger when there is more room there, never higher than that room, and it scrolls inside itself.
- The popover closes on an outside click (on neither the trigger nor the portaled body) and on any scroll.
- `pick`: when `moveAction` refuses, the popover stays open with the reason, so the operator can try a different bucket. On success the route is refreshed.

## `src/app/(panel)/apps/NewFolderButton.tsx`

### `NewFolderButton`

A "+ New folder" button that expands into an inline name field when clicked. It keeps the `/apps` top bar uncluttered when no operator is in the middle of creating a folder.

- On success the form collapses and is cleared (`formRef.current?.reset()`, `setOpen(false)`) so a second folder add starts fresh.

## `src/app/(panel)/apps/RecheckButton.tsx`

### `RecheckButton`

The small refresh icon shown next to an "up to date" badge on `/apps` (git and image apps). It only renders the button: the badge owns the action and state. The icon spins while `pending`, turns red with the error in its tooltip after a failed check, and has an `aria-label` naming the app. It is 24 px square with a negative vertical margin so it does not make the row taller.

## `src/app/(panel)/apps/AppSelection.tsx`

Selecting apps on `/apps` to update only those, in the order they were clicked. Admins only: `AppsPage` wraps the page in the provider and adds a narrow first column (`select`) only for them; external apps get no box.

### `AppSelectionProvider`

Holds `order`, the selected app names in click order. Clicking a selected app takes it out and the ones after it move up a number. The selection lives in the browser only and is cleared once a queue is started.

### `SelectAppBox`

A checkbox-like button in each panel app's row: empty when not selected, filled with the app's number in the update order when selected. Bigger on narrow screens for touch.

### `UpdateSelectedButton`

Shown in the header next to Update all once something is selected: "Update selected (N)" plus "Clear". It confirms with the numbered list, then closes the dialog, clears the selection and starts the queue through `useStartUpdateQueue` (so the strip shows a loader at once); progress shows in `UpdateQueueStrip` like Update all. Disabled while a start is in flight. Names no longer in the list (`validNames`, the panel apps) are dropped.

## `src/app/(panel)/apps/UpdateAllButton.tsx`

### `UpdateAllButton`

"Update all" in the `/apps` header: the agent checks the apps one at a time and updates each one that has something new, never two at once. Confirming closes the dialog and starts the queue through `useStartUpdateQueue`, so the strip shows a loader at once. The queue's progress is shown by `UpdateQueueStrip`, below the header. The button is disabled while a queue runs or a start is in flight.

## `src/app/(panel)/apps/UpdateQueueContext.tsx`

The live update queue shared by the `/apps` page. `AppsPage` wraps everything in it, with the queue it read from the agent.

### `UpdateQueueProvider`

Holds the queue and follows the agent every 2 s while it runs (`appUpdateQueueAction`); when it ends it refreshes the page so the Updates column shows the new state. A page refresh that hands down a newer queue (Update all or Update selected started) replaces the local one (`seenInitial`). Also holds `starting` (`{ names, error }`, `names` null for Update all) between the click and the agent's answer.

### `useStartUpdateQueue`

Returns `(names, run)`: sets `starting` right away, runs the server action, and on success fetches the queue (`appUpdateQueueAction`), stores it (which starts the polling), clears `starting` and refreshes the page in the background. On failure it keeps `starting` with the error so the strip can show it. Exists so the banner appears instantly instead of after the action and page re-render (a few seconds).

### `QueueAwareUpdates`

Wraps a panel app's Updates cell. While a queue runs, the app's queue state replaces the cell (commits behind or the update check): `checking` or `updating` with a spinner for the app in progress, `queued #N` (its place among the apps still waiting) for one that waits, and its result (`updated`, `up to date`, `update failed`, `skipped`) once done, until the page refresh at the end. With no queue running, or an app not in it, the normal cell shows. While a start is in flight, the apps being added (all, for Update all) show `queued`.

## `src/app/(panel)/apps/UpdateQueueStrip.tsx`

### `UpdateQueueStrip`

The update queue on `/apps` (started by Update all or Update selected): which app is being checked or updated, which wait, and what happened to the ones done. It reads the queue from `UpdateQueueProvider`, which follows the agent while the queue runs. The last run's result stays until it is dismissed (remembered in `panel.db`) or the next run starts. While `starting` is set and no queue runs, it shows "Starting the update queue for ..." with a spinner instead (or the start error, dismissable); if a queue already runs, the running strip gets an "Adding ... to the queue" line.

- `notable`: up-to-date apps are only counted; the rest (results other than `up_to_date`) get a line each.

## `src/app/(panel)/apps/UpdateStatusSlot.tsx`

Server components for the Updates cell when the page-load auto-check is on. `AppsPage` starts every app's check at once and hands each row its own promise; `GitStatusSlot` and `ImageStatusSlot` wrap that promise in a `Suspense` boundary so the page is sent straight away and each cell fills in as its own check answers.

- `Checking`: the fallback, a spinner and "checking…". Pure markup, so it renders on the server with the shell.
- `GitResolved` / `ImageResolved`: await the promise, then render the same `GitStatusBadge` / `ImageStatusBadge` the page always showed. A failed check resolves to `undefined` (the page catches it), which the badges already show as a dash / "not checked".

## `src/app/(panel)/apps/[name]/AppServiceControls.module.css`

- `.pill:empty`: the pill is a permanently mounted live region (see `AppServiceControls`). When idle it must stay in the accessibility tree (`display: none` would drop it and screen readers would skip the next outcome announcement), but it must not take layout space or an `.actions` flex gap, hence `position: absolute`, no padding, no border.
- `.ctrl`: `align-self: center` so the buttons do not stretch to a multi-line error pill's height.
- `.err`: errors persist and must be fully readable on any device (a `title` tooltip does not exist on touch), so they wrap instead of truncating (`max-width: 480px`, `100%` on phones).
- `@media (max-width: 768px)` `.pill { order: 1 }`: below 768px `.head` wraps and `.actions` becomes left-anchored, so a leading pill would push the buttons sideways on mount and snap them back on dismissal (a mis-tap hazard). There the pill renders after the buttons; on desktop the row is right-anchored and grows leftward, so the leading pill never moves the buttons.
- `@media (prefers-reduced-motion: no-preference)`: the fades are enhancement only. With reduced motion the pill must stay fully visible (an always-on animation would jump to its final `opacity: 0` frame and the confirmation would never be seen). The JS removal after `SUCCESS_DISMISS_MS` is the source of truth for dismissal.
- `.ok` `animation: fadeInOut 4s ease forwards`: the duration must match `SUCCESS_DISMISS_MS` in `AppServiceControls.tsx`; `forwards` holds `opacity: 0` until React empties the pill.

## `src/app/(panel)/apps/[name]/AppServiceControls.tsx`

### `AppServiceControls`

The Start / Stop / Restart row on `/apps/[name]`. The clicked button swaps to a spinner until the agent's `systemctl` call AND the revalidated status badge land (the transition covers both); the other two buttons are disabled meanwhile so conflicting systemd operations cannot be queued. The outcome shows in a pill in the same row: the green "App started" pill auto-fades after `SUCCESS_DISMISS_MS`; red errors wrap to full text and persist until the next action.

### `Props`

- `startAction`, `stopAction`, `restartAction`: bound server actions from `/apps/[name]/page.tsx`.
- `active`: the systemd `ActiveState` of the unit at server-render time (`active` / `inactive` / `failed` / `activating` / ...); `""` when unknown.
- `unassigned`: true when the app has no routing slot. Start/Restart would bind its stale port, so both stay greyed ("Assign a domain first") until a domain is assigned.

### `SUCCESS_DISMISS_MS`

`4000`: how long the success pill stays before fading out. Must match the `fadeInOut` animation duration in the CSS module.

### `isRedirectError`

Next signals `redirect()` from a server action by rejecting the client promise with an error whose `digest` starts with `NEXT_REDIRECT` (the SPA navigation happens regardless). That is control flow, not a failure.

### Behaviour

- A `useEffect` auto-dismisses success pills; errors stay up until the next action.
- `isDown` / `isUp` grey out the no-op button for the unit's current state: a down unit (`inactive`, `failed`) has nothing to stop, an up one (`active`, `reloading`, `activating`, including crash-looping) nothing to start. Restart works from any state, and an unknown state (`""`) disables neither. `revalidatePath` in the actions refreshes `active` after every operation.
- `run`: if the action throws a redirect error (session expired, so the action `redirect()`s to `/login` before its own try/catch), the router is already navigating, so the spinner is kept and control flow is not misreported as a failure. Anything else thrown is transport-level (network drop, server gone) and is shown as an error.
- The `<span role="status">` is a permanently mounted live region: screen readers only announce text changes in a region that already exists in the accessibility tree, so the span stays rendered (collapsed via `.pill:empty`) when idle.

## `src/app/(panel)/apps/[name]/DeleteAppButton.tsx`

### `DeleteAppButton`

Styled replacement for the old `window.confirm()` delete prompt. It adds a "wipe source directory" checkbox so the operator can pick whether `/srv/apps/<name>` stays on disk (the default, useful for re-deploys that keep `node_modules` / `.git`) or gets `rm -rf`'d. For a Docker app the same checkbox deletes its data volumes instead. A folder outside `/srv/apps` (`isPanelAppFolder`) is never deleted by the panel: the dialog says that it stays and offers no checkbox for it.

- `docker` (prop): set for a Docker app: its image and data volume names, and the Git `checkout` it is built from (`null` for an image from a registry).
- `onConfirm`: `deleteAppAction` redirects to `/apps` once the app is gone; what comes back to the dialog is the agent's refusal, shown as the error. `redirect()` throws a special `NEXT_REDIRECT` error to navigate; that is expected on success and is not treated as a UI error.

## `src/app/(panel)/apps/[name]/DockerImagePanel.tsx`

### `BuildInfo`

A Docker app built from Git: what it builds (`context`, `dockerfile`) and which commits run (`currentCommit`, `previousCommit`).

### `DockerImagePanel`

The "Image" section of a Docker app's page. Check asks the registry whether the image's tag points at a newer build (one network call, on demand so the page never waits on a registry). Update pulls the tag again and moves the app onto it; the agent rolls back to the previous image when the new one does not come up. Either way the operator watches the task log. An app built from Git (`build`) shows its running build and commit instead; its updates are new commits, handled by the Updates section (`UpdatesPanel`).

## `src/app/(panel)/apps/[name]/DomainForm.tsx`

### `DomainForm`

Domain (routing slot) picker on `/apps/[name]`. Picking another slot moves the app to that slot's port and restarts it; "No domain" stops and disables the app, so that choice goes through a confirm first (`onSubmit` prevents the submit and opens the dialog unless `confirmedRef` is set). Save stays greyed out until the value differs from what the server has, the same UX as the entrypoint editor.

### `Props`

- `current`: the slot the app is bound to now; `null` when unassigned.
- `slots`: slots this app may pick: unowned ones plus its own.
- `unavailable`: slots kept out of the picker, with the reason, for the hint line.
- `docker`: a Docker app; the slot's port is where its container is published.

### Behaviour

- `useEffect` on `currentKey`: `revalidatePath` after a save makes the server's binding the clean baseline, so `selected` is reset to it.
- `selectRef` reset workaround: React 19 resets the form after a successful action; the `<select>` DOM snaps to its default option while React's value (unchanged between renders) is never re-written. The form's `reset` listener re-applies the value in a `queueMicrotask` once the reset has landed. Same workaround as `DeployForm`.
- `showCurrentExtra`: the current binding may not be a site (an app deployed with its own vhost); it is kept selectable so the form can always show where the app is.

## `src/app/(panel)/apps/[name]/BeforeRestartForm.tsx`

### `BeforeRestartForm`

Uses `useFormActionState`, so the select keeps its value after a save. Admin only, on a Node app's page. A select of Off and the approved commands (MCP page, Commands tab); the chosen one runs in Update and Update all after the build and before the restart. A deploy from the wizard or a single Install, Build or Rebuild stage does not run it. The text says that a failure keeps the previous version and that database changes are not undone.

## `src/app/(panel)/apps/[name]/EntrypointForm.tsx`

### `EntrypointForm`

Inline editor for an app's systemd `ExecStart` (stored as `apps.entrypoint`). Saving rewrites the unit's `ExecStart` line and restarts the app, so the button is greyed out until the value actually changes, the same UX as the repo-URL editor next to it.

- A `useEffect` re-syncs `value` when `initialValue` changes: `revalidatePath` after a save makes the new value the clean baseline.

## `src/app/(panel)/apps/[name]/EnvEditor.tsx`

### `EnvEditor`

- The textarea style is full container width (`width: "100%"`) with only-vertical resize (`resize: "vertical"`), so the button below never gets pushed out of view by an over-eager horizontal drag.

## `src/app/(panel)/apps/[name]/EnvFilesEditor.tsx`

### `Props`

- `initialData`: the server-fetched file list (detail page), so there is no load flash. When omitted (deploy form), the component fetches on mount.
- `preDeploy`: deploy-form context. There may be no systemd unit to restart yet, and Deploy restarts the app anyway, so only plain Save / Create show (no "and restart" variants).
- When the panel does not answer, every action says so (`NO_ANSWER`) and what was typed stays.

### `FileCard`

- `saved`: what is on disk as far as this card knows: the listed content, or what it last saved. The listing is not re-read after a save.
- `listed`: a Rescan (or, on the deploy form, another app name's listing) brings new content for this path. The card shows it unless there are unsaved edits (`content === saved`), so Save never writes back a stale copy over what is on disk now; `saved` always follows the new listing.
- The header row is the toggle button (left) plus a delete button (right).

### `CreateForm`

- `existing`: paths of the files listed above.
- The create handler refuses a path already in `existing` (after stripping leading `./`): the agent overwrites an existing file, so the default `.env` here would silently replace the app's real one with what was typed below. The message tells the operator to edit it above instead.
- The path input is a fixed source-dir prefix plus an editable relative path, mirroring the deploy form's source-folder control.

## `src/app/(panel)/apps/[name]/RepoUrlForm.tsx`

### `RepoUrlForm`

Inline editor for `apps.repo_url`. The "Save" button is greyed out until the operator edits something, like the panel's other in-place editors. After a save the button greys back out and a "Saved" pill shows briefly.

- A `useEffect` re-syncs `value` when `initialUrl` changes: `revalidatePath` after a save re-renders the page server-side, and the new server value becomes the new clean baseline.

## `src/app/(panel)/apps/[name]/UpdatesPanel.tsx`

### `Props`

- `status`: snapshot from `agent.apps.gitStatus(name)` taken at server-render time; `undefined` when the call failed or was skipped (no code on disk).
- `sourceMissing`: the source folder is missing or empty, so there is nothing to check.
- `updateAction`: server action that triggers pull + reinstall + restart on the agent.
- `docker`: a Docker app built from Git; Rebuild runs `docker build`, not npm.

### `UpdatesPanel`

The "Updates" section on `/apps/[name]`. Shows the git status and two explicit buttons: Check for updates (re-runs the server fetch via `router.refresh`) and Rebuild (calls `updateAction`, which runs pull + `npm ci` + `npm run build` + `systemctl restart` on the agent, then redirects to `/tasks/<id>` so the operator watches the live log). The inline status mirrors the logic of `GitStatusBadge` on `/apps`, but laid out as a multi-line block instead of a single pill, so SHAs are always visible without hovering.

- `onCheck`: `router.refresh` re-runs the server component, which calls `agent.apps.gitStatus` again with a fresh `git fetch` on the agent side; the `status` prop updates on the next render.
- `canRebuild`: Rebuild is sensible whenever there IS a repo and the checkout is not diverged. When diverged, `git pull --ff-only` would refuse; the operator must resolve it manually first.
- Status block: when `status` is undefined (and the source is not missing) the status call failed, so this is not "still checking". It used to read "(checking...)" forever; it now says "unavailable (the agent did not answer) - use Check for updates to retry".

## `src/app/(panel)/apps/[name]/page.tsx`

The app detail page (`AppDetailPage`) for panel-managed, external and Docker apps.

### `AppDetailPage`

- Only a 404 or 400 of the agent is "not found"; any other failed read shows that the app could not be read right now.
- `await requireSession()` is checked here, not only in the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- `isAdmin` / `initialRepoUrl`: secrets are for admins only (who are also the only ones the forms let save): the project env files, and a token in the repository URL (`https://user:token@host/...`), which is left out of the URL for everyone else.
- Routing slots (`allSlots`, `freeSlots`, `unavailableSlots`) feed the Domain picker (panel apps) and the recovery form (external apps). Slots bound to another app or sitting on a quick-install service port are left out of the picker entirely, not shown greyed; `unavailableSlots` carries their reasons for the hint line.
- `unassigned`: `subdomain ''` plus `port 0` is the marker `applyAppRouting` writes on unassign.
- `initialEnvFiles`: project `.env*` files live inside the source dir. The fetch is skipped when the folder does not exist (the agent would just 404); `EnvFilesEditor` falls back to a client-side load plus an inline error if this comes back `null`. External apps get the deploy form's own editor, which loads by itself. Docker apps and non-admins also get `null`.
- `gitStatus`: a snapshot of the git state for the Updates section. Skipped for external apps (no panel-managed repo URL stored) and when there is no code on disk (git would just error). A Docker app built from Git (`app.docker_build`) has a checkout like a Node app, so it is checked too.
- `portSites` / `rootKeypairs`: the recovery form needs port-mode sites (routing slots) and root deploy keys, the same data shape `/apps/new` uses. They are fetched only when the form is actually rendered (external apps), to keep panel-managed page loads cheap.
- External branch, `notDeployed = !app.active`: the panel writes the app row only on Deploy, so an app pulled / installed / built from the deploy form but not deployed yet lands here too. Without a unit of its own it is that, not someone else's app; the section is titled "Finish deploying" instead of "Set up panel management".
- External branch: the deploy form carries the Project env files editor itself once the folder has code; a second editor on this page showed every file twice, so there is none.
- Docker branch, `canManage` / `env`: the env file holds secrets, so it is read for admins only, who are also the only ones the settings form would let save.
- `<NginxCustomCard>` (from the domain page's folder) sits under the Domain card of Node and Docker apps that have a domain: the same custom nginx directives editor as on `/domains/<domain>`, for the app's vhost.
- The two-card grids use `gridTemplateColumns: "repeat(auto-fit, minmax(min(100%, 280px), 1fr))"`: side by side while both fit, one above the other on a phone.

## `src/app/(panel)/apps/new/DeployForm.tsx`

The GitHub-pull / manual deploy form used by `/apps/new` and by the external-app recovery flow on `/apps/[name]`.

### `Props`

- `checkSourceState`: server action that probes `/srv/apps/<name>/` and returns whether it is `missing` / `empty` / `populated`. The Deploy button is disabled until this resolves to `"populated"`; otherwise the agent would write a systemd unit pointing at an empty folder.
- `sourceMethod`: `"github"` shows the Repository URL field and submits `repo_url` so the agent's deploy task git-clones into `source_dir` first. `"manual"` (the default) assumes the code is already in `source_dir`.
- `rootKeypairs`: host-alias names from `/root/.ssh/config` that have a private key on disk under `/root/.ssh/<name>`. Surfaced as a clickable list so the operator can pick one and build the correct URL form without guessing whether the alias goes in user@ or host position.
- `lockedName`: when set, the App name input is rendered read-only and pre-filled with this value. Used by the external-app recovery flow on `/apps/[name]`, where the operator is binding an existing `/srv/apps/<name>/` folder to panel management; the name is fixed by the URL and must not change.
- `initialRepoUrl`: optional pre-fill for the Repository URL field. Used by the external-app recovery flow so the operator's saved repo URL (if any) shows up without re-typing.

### `APPS_BASE_DIR`

`"/srv/apps"`, hard-coded by the agent (`agent/src/handlers/apps.rs`, `APPS_BASE_DIR`). All panel-deployed apps live under this prefix; the operator only picks the leaf folder name, which is always the app name itself.

### `DeployForm` state

- `sourceState`: cached folder state for the current name. `null` = unknown (not checked yet, or the name does not pass the agent's validator). Deploy stays disabled unless this is `"populated"`.
- `sourceChecking`: `true` while the source-state probe is in flight. It hides the disabled-tooltip flicker when the operator quickly types a valid name.
- `lastStepRef`: which submit button was last clicked, so `TaskProgress`'s `onComplete` knows whether to bounce the operator back to `/apps` (only on Deploy / All) or leave them on the form to continue staging (Pull / Install / Build).
- `pickedSlotKey`: the picked slot is tracked via a stable string `"domain|port"` key (`slotKey`) instead of an object reference, for two reasons: (a) it survives reference changes if the server re-renders `portSites`; (b) it makes the select element's `value` prop a primitive string, so React's reconciler can detect changes reliably even after the form is reset.
- `execStart` (empty by default: a new app gets `/usr/bin/npm start`, one that was deployed before keeps its own command): it must survive the post-action `form.reset()` (React 19) like the other operator-typed fields, or a multi-step deploy silently empties it.

### Form reset workaround (`formRef`, `selectRef`, `nameRef`, `repoUrlRef`)

React 19 calls `form.reset()` after a successful server action. The DOM resets all fields (the `<select>` snaps back to the first option), and for controlled inputs whose React-computed value did not change between renders the reconciler skips re-writing the DOM, leaving the visual reset stuck. The `reset` event listener re-applies the React state (slot, name, repo URL, exec start) to the DOM. It is deferred with `queueMicrotask` so it lands after React's reset has finished and overwrites the cleared DOM values, not the values already there.

### Source-folder probing

- The probe effect runs whenever the name changes. It is debounced (250 ms) so the agent is not hammered on every keystroke, and stale-result guarded via `cancelled` so an in-flight probe for an old name cannot overwrite a newer name's result. A short name (fewer than 2 characters) would not satisfy the agent validator anyway, so the round trip is skipped there.
- `reprobeSourceState`: re-probes whenever a pipeline step finishes successfully. Pull most obviously flips the folder from empty to populated, but Install / Build also touch on-disk state, and the operator may also have copied files into `/srv/apps/<name>` in another terminal between steps.

### Rendered form

- Hidden `source_dir`: the agent always provisions code under `/srv/apps/<name>`; a hidden `source_dir` computed from the app name is submitted so the operator cannot point the deploy at an arbitrary path on disk.
- Hidden `subdomain` and `port`: they come from the chosen site; submitted as hidden fields so the existing server action signature stays unchanged.
- Deploy-key alias buttons: if the Repository URL field is empty or does not already use the `git@alias:` form, a template is injected (`git@<alias>:owner/repo.git`); otherwise only the alias is swapped and the owner/repo path is kept.
- Project env files (`EnvFilesEditor` with `preDeploy`): the files the app's framework actually loads (e.g. Next.js `.env.local`). Editable once the source folder has code (after Pull), so the operator can create/edit `.env` before Build and Deploy. Its Save/Create buttons are `type="button"` and call the agent directly, so they do not submit this deploy form.
- Hidden `issue_ssl` (empty) and `skip_dns_check` (`on`): SSL and DNS for this subdomain are owned by the `/domains` site; the apps deploy reuses whatever is already set up there.
- Source-folder gate hint: visible whenever Deploy would be disabled because `/srv/apps/<name>/` does not have any code yet. It is wrapped in a stable-height container so the button row does not jump up when the hint disappears after a successful Pull.
- Four-stage pipeline buttons: each button submits the same form with a different `step` value, and the agent only runs the matching stage. Pull / Install / Build are "preview" stages: they do not write to `panel.db`. Deploy commits the systemd unit and persists the row.
- `TaskProgress` is keyed by task id: each step starts with an empty log and its own status, not the previous step's lines under the new task's id.
- `onComplete`: the folder state is re-probed after any succeeded step (Pull flips empty to populated, Install/Build can change the file count too, and the operator may have copied files in by hand between steps). Only after a succeeded Deploy or All step is the operator bounced back to `/apps`, so they see their new row once the systemd unit is up; Pull / Install / Build are preview stages and leave them on the form to continue staging.

## `src/app/(panel)/apps/new/DockerForm.tsx`

### `DockerFormValues`

The form's fields as strings, as the inputs hold them.

- `source`: `"image"` = pulled from a registry; `"git"` = built from a Dockerfile.

### `Props`

- `imageInfo`: what a pulled registry image declares.
- `buildInfo`: what an app's last build from Git declares.
- `mode: "new"` variant, `rootKeypairs`: host aliases with a deploy key on root, for private repositories.
- `mode: "edit"` variant, `slot`: the app's routing slot; `null` while it has no domain.

### `DockerForm`

`savedEnv` is the saved env as text, `null` when it could not be read: then the box is not shown and the env stays as it is. An edited env is sent with what the form had seen before (`env_before`), so a save does not undo a change made meanwhile (`envChangedMeanwhile`); an untouched one is not sent at all. Deploys a Docker app (mode `"new"`, on `/apps/new?method=docker`), or changes a Docker app's settings and redeploys it (mode `"edit"`, on its page). Submits to `deployAppAction` with `runtime=docker`.

- From a registry: Pull fetches the image and reads what it declares (port, folders) into the empty fields; Deploy starts it.
- From Git: Pull clones the repository into `/srv/apps/<name>`, Build runs its Dockerfile (and reads what the result declares), Deploy starts it. Saving changed build settings in edit mode pulls and builds again.
- The form is submitted by hand (FormData from the form plus the clicked button's step), not through `<form action>`, so React never resets the fields after a step.

### State and helpers

- `built`: a build of this app exists (from Git), so Deploy can start it. Starts `true` in edit mode.
- `applyInfo`: fills the container port (first exposed port) and the volumes (folders) from what the image declares, without overwriting anything the operator typed.
- The probe `useEffect`: an image already on the server, or an earlier build of this app, describes itself without a Pull or Build, so the form asks (`buildInfo(name)` for Git, `imageInfo(image)` for a registry image) 600 ms after the name/image stops changing, with a `cancelled` guard; a Git name shorter than 2 characters is not probed. A successful Git answer also sets `built`. `applyInfo` only calls state setters, so it is not a dependency of the effect.
- `onSubmit`: new build settings only take effect in a new build, so in edit mode a Deploy of a Git app whose build settings changed (`buildChanged`: context, dockerfile or build args) is upgraded to step `"all"`.
- `memory_mb` input is `required`: an emptied box used to reach the action as `Number("") = 0`, which means no limit.

### `InstallDocker`

Shown instead of the form until Docker is on the server.

## `src/app/(panel)/apps/new/page.tsx`

### `NewAppPage`

- `await requireSession()` is checked here, not only in the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- `sourceMethod`: `method=github` asks for a repo URL; the agent will git-clone plus `npm install` into `source_dir` before starting the unit. No method param is the legacy flow (the operator already put code into `source_dir` manually). `method=docker` renders the Docker form.
- `portSites`: unowned slots only (`freeSlotsFor("")`). A slot bound to another app or a quick-install service is never offered to a new app (the agent would 409 on the port anyway).
- `rootKeypairs` (GitHub and Docker flows): the aliases the operator can use as hostnames in `git@<alias>:owner/repo.git` URLs. The agent runs git as root, so only root's `~/.ssh/<name>` keypairs are usable. The list is filtered to `keypair_name`-bearing login-key rows that are `authorized`: the panel-generated keypairs, which have a Host block in `~/.ssh/config` and a private key on disk. A keypair put in `~/.ssh` by hand (`authorized: false`) may have no Host block.

## `src/app/(panel)/apps/page.tsx`

The `/apps` list page (`AppsPage`). `?folder_left=<app>`: the app was deleted but its folder could not be removed; the page says so with a link to Files.

### `buildAppRow`

Builds the row data for one app. Extracted so every bucket (named folders, ungrouped, external) renders rows with the same cell layout. `folderMeta` is `null` for external apps (they cannot be foldered) and carries the folder picker context for panel-managed apps.

- `isImageApp`: a Docker app pulled from a registry (`runtime === "docker"` and no `docker_build`) has no checkout; its updates come from the registry. One built from Git is checked like a Node app.
- `updatesCell`: the Updates cell as before; for a panel app it goes inside `QueueAwareUpdates`, so a queued app shows its queue state instead.
- `_key: a.name`: the row key for `AppFolderSection` (not a column). The Updates and Comment cells hold per-app state that must not slide to another app's row.
- `select`: the `SelectAppBox` for Update selected (empty for external apps). The column (`SELECT_COLUMN`) is only added for admins, and only then is the page wrapped in `AppSelectionProvider`.

### `AppsPage`

- `await requireSession()` is checked here, not only in the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- Both preferences are read first (local SQLite, sub-millisecond): the apps-wide toggle (`getAutoCheckUpdates`) gates the per-app git fetches below; the n8n-specific one (`getN8nAutoCheck`) gates the quick-install registry probe. They are deliberately independent so the operator can keep app checks on without paying for Docker Hub, or vice versa.
- `agent.quickInstall.list({ checkUpdates: false })`: the recipe list without the Docker Hub probe, so it answers at once and the page (and the `tailscale` card) does not wait on the network.
- `checkedRecipes`: only when n8n's own auto-check toggle is on (in its settings popup), NOT the apps-wide one. A second `quickInstall.list({ checkUpdates: true })` reaches out to Docker Hub for the n8n image tag (6 s timeout). It is not awaited: `CheckedQuickInstallStrip` sits in a `Suspense` boundary whose fallback is the strip built from the quick list, and it swaps in the checked list when it arrives. A failed probe falls back to the quick list. `stripProps` holds the rest of the strip's props so both renders get the same ones.
- `agent.tailscale.status()`: local CLI calls with an 8 s cap on the agent side; answers at once when Tailscale is not installed.
- `agent.apps.updateQueue()`: the Update all queue, held in the agent's memory, answers at once.
- `tailscale`: only the phase and the tailnet IP reach the client (`tailscaleCard(tsStatus)`); the full status carries the login link, which the dialog fetches for admins only.
- `gitStatuses`: for every panel-managed app, a `git fetch` starts in parallel and local HEAD is compared to upstream, to show "up to date" versus "N behind" on each row. The map holds the unawaited promises: the page never waits for them. Each row's `GitStatusSlot` (`UpdateStatusSlot.tsx`) streams its badge in when its own check answers, so one slow or unreachable remote (the agent gives up after 15 s) only keeps its own cell spinning. Before this the page awaited every check, after the quick-install list, so it showed nothing until the slowest app had answered. External apps (no panel-managed unit) are skipped, since there is no clean way to know which directory they live in. The whole thing is skipped when the operator has turned auto-check off and the per-row Check button covers the same ground on demand. A failed fetch resolves to `undefined` and the row renders a dash.
- `imageStatuses`: Docker apps from a registry ask the registry instead (10 s cap per app on the agent), streamed the same way through `ImageStatusSlot`. A failed check resolves to `undefined` and the cell says "not checked".
- Panel-managed apps are bucketed by `folder_id` (`panelApps`, `externalApps`, `folderList`).
- Rendering: named folders come first, in their persisted sort order. The Ungrouped section is always shown when it has at least one app, OR when there are no folders yet (so the operator sees their apps even without creating folders first). The External section holds apps drift-detected from `/srv/apps/`; they cannot be foldered because they have no `panel.db` row, and folder assignment lives there.

## `src/app/(panel)/audit/audit.module.css`

- `.msg`: a message can be a whole command line or a git error. It is clamped to three lines, then an ellipsis (`-webkit-line-clamp: 3`); the cell's `title` has the rest. Without this, one entry pushed the row (and the page) far past the card.

## `src/app/(panel)/audit/page.tsx`

### `AuditPage`

- Admins only: every Terminal command is in the audit log word for word (passwords typed on a command line included), with targets and error text, so it is restricted like the logs and task logs.
- `listAuditDays()` returns days newest to oldest.
- `currentDay` default: the newest day that has logs, or today if the log is empty entirely. Future requests are clamped to today, so a copy-pasted URL with `day=2099-01-01` does not pretend there is a future day.
- `prevDay` (older day): the first day in the list strictly older than `currentDay` (if the current day has logs and is in the list, that is simply the next index).
- `nextDay` (newer day): walk the list backwards (oldest to newest) and take the first one strictly newer than `currentDay`; going beyond today is not allowed even if the log somehow has future entries.

### `renderActor`

Renders the Actor cell, with three states:

- `actor_email` present: the user who performed the action; show the email.
- `actor_id` present but no email: the user row was deleted; show `#<id>` so log forensics still have something to grep for.
- both null: a system-driven event (e.g. a failed login that did not match any user, where `writeAudit` is called with `actorId: null`); show "system" in muted text.

## `src/app/(panel)/backups/BackupRunner.tsx`

### `BackupRunner`

- The run button stays disabled (`pending || running`) until the backup task ends, not just until the agent accepted it; the snapshot list refreshes when it does.

## `src/app/(panel)/backups/page.tsx`

### `BackupsPage`

Backups: restic copies of this server's files and databases, kept on this server for getting things back. Restic calls each copy a "snapshot"; the page says "backup" so it is never mistaken for a server snapshot (the move to another server, `/server-snapshots`).

- A list that cannot be read shows an error; "No backups yet" appears only when the agent says there are none.
- The list and the settings are read separately, so one that fails does not hide the other. Times are in the panel's time zone.
- `await requireSession()` is checked here, not only in the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- The repository-password note says where the password lives (`install.sh` writes it; the agent reads `RESTIC_PASSWORD` from `.env`), never the key itself.

## `src/app/(panel)/backups/ScheduleSection.tsx`

Automatic backups: the switch, the interval, time and what is kept, then the next run, the last result and the sizes (also of a backup by hand, with automatic ones off). Save shows only when something changed. The page keys it on the saved values, so a change made elsewhere (MCP) replaces what the form shows. While a backup or a copy runs, the page reloads its data every 5 seconds.

## `src/app/(panel)/backups/OffsiteSection.tsx`

The copy outside the server: form, Test connection, state, Turn off. The key fields are never filled in. After the first Save it opens `PasswordDialog` once, because a copy without the backup password is worth nothing. Hidden when the server's own repository is already remote.

## `src/app/(panel)/backups/PasswordDialog.tsx`

What to keep outside the server, in plain words, and the backup password after the panel password and two-factor code. With a copy set up also the lines that restore it; they name the place but never hold the password or keys.

## `src/app/(panel)/backups/PasswordNotice.tsx`

The button that opens it from the note on the page.

## `src/app/(panel)/backups/backups.module.css`

Layout of these sections; 44 px controls on touch and phones.

## `src/app/(panel)/cron/CronForm.tsx`

### `Props`

- `users`: Linux users (from `/etc/passwd`) the agent considers cron-eligible, used as a dropdown of valid user values. When the list comes back empty (e.g. the agent is down), the default `root` is used.

### `CronForm`

- `choices`: fallback (`[{ name: "root", uid: 0, home: "/root" }]`) so the dropdown is always usable even if the agent's `/system/users` call failed during page render.

## `src/app/(panel)/cron/page.tsx`

### `CronPage`

- Admins only: a job's command line often carries a token or a password (a curl with an API key, a database dump), so it is restricted like the audit log.
- `/system/users` is cheap and stable, so fetching it on every page load is fine. When it fails the page says so and only root can be picked. A list that cannot be read is `ReadFailed`, never "No cron jobs yet".

## `src/app/(panel)/dashboard/FolderBreakdown.tsx`

### `MIN_SHOWN`

`1024 * 1024` (1 MiB): folders smaller than this are left out of the list (they are still counted in the totals).

### `FolderBreakdown`

"What uses the space on /": the key folders' sizes, measured by the agent with `du`. Loaded after the page renders (via `folderSizesAction`), because a first measurement reads the whole disk and can take a minute; the agent then serves the result for 10 minutes.

- The mount `useEffect` calls `load(false)` exactly once, on mount; that is why it carries an `eslint-disable-next-line react-hooks/exhaustive-deps`.
- The kind cell is `""` rather than `null` when a row has no badge: the Table shows `-` for a missing cell.

### `buildRows`

Rows are ordered biggest first, each folder followed by the listed folders inside it (children), then what no listed folder covers ("Everything else" = `used_bytes` minus the listed top-level folders) and the filesystem's reserve ("Reserved for root by the filesystem" = `total_bytes - used_bytes - avail_bytes`), so the rows add up to the Used figure of the Disks table. Both extra rows appear only when at least `MIN_SHOWN`.

## `src/app/(panel)/dashboard/folders.ts`

### `folderSizesAction`

Folder sizes on `/` for the dashboard. A forced re-measure (`refresh = true`) reads the whole disk, so only an admin may ask for one (`requireAdmin`); a plain read needs only a session.

## `src/app/(panel)/dashboard/grid.module.css`

- `.infoRow`: Disks and Network side by side. `minmax(0, 1fr)` lets tables shrink below their intrinsic content width (the default is `auto`, which would keep both tracks at content width and overflow on narrow viewports). Direct-child sections get `margin-bottom: 0` (`.infoRow > *`) so the row owns the vertical rhythm instead of double-spacing via the inner `.section` rule. Below 760px it becomes one column.
- `.sectionHead` and the rules after it style "What uses the space on /" (`FolderBreakdown`).

## `src/app/(panel)/dashboard/page.tsx`

### `DashboardPage`

- `await requireSession()` is checked here, not only in the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- `agent.apps.list().catch(() => null)` (and `agent.ssl.list()` likewise): `null` means the agent did not answer, which must not read as "0 apps" or "all healthy".
- `servingCerts`: orphan certs (site removed, cert kept) are not "expiring" in any sense the operator can act on; the agent flags them `serving === false`, and they are excluded. Expired = `days_remaining < 0`; expiring = `0 <= days_remaining < 30`.
- The "Memory used" `HealthChart` is a percentage: the chart's top is 100, not the highest sample so far, which drew a flat line along the top edge.

- A reading the agent did not give (`fetchLoadOne`, `fetchMemUsedPct` in `samples.ts`) is `null`, which the chart shows as "No reading", never as 0.

## `src/app/(panel)/databases/ChangePasswordButton.tsx`

### `ChangePasswordButton`

Resets the password of a MariaDB user or a Postgres role from a popup. Engine-agnostic: the page binds the target identity into `action`, so this component only deals with the password string. Leave the field blank to let the server generate one; on success the new password is shown once (the panel never stores it), with a reminder to update the app's DB config.

- Once the new password is shown, the dialog has Copy instead of Cancel and does not close on Escape or a click beside it (`lockDismiss`); `onConfirm` then just closes it.

## `src/app/(panel)/databases/CreatePgDbForm.tsx`

### `CreatePgDbForm`

Creates a Postgres database. Optionally assigns ownership to an existing role at creation time; this is recommended, because a database owned by `postgres` requires an extra schema grant before the application role can create tables. The owner dropdown is pre-filled with every login role the panel currently sees (`roles`).

## `src/app/(panel)/databases/CreatePgUserForm.tsx`

### `RESERVED_USERS`

`["postgres", "rdsadmin"]`: a mirror of the agent's `RESERVED_USERS` list in `agent/src/handlers/postgres.rs` (plus the agent's `pg_*` prefix rule). The client-side check saves a round trip and gives inline feedback; the agent re-enforces it server-side.

### `CreatePgUserForm`

Creates a Postgres login role with an optional password (the server generates one if omitted) and an optional SUPERUSER flag. There is no host field: Postgres does not tie roles to hosts; access from outside localhost is gated by `pg_hba.conf`, which the panel does not touch.

## `src/app/(panel)/databases/CreateUserForm.tsx`

The MariaDB create-user form.

### `RESERVED_USERS`

`["root", "mariadb.sys", "mysql", "sys", "debian-sys-maint", "pdns", "mail", "panel"]`: a mirror of the agent's `RESERVED_USERS` list in `agent/src/handlers/databases.rs`. Keep the two in sync. The agent re-enforces this server-side, but blocking on the client saves a round trip and gives the operator inline feedback.

### `CreateUserForm`

- `onSubmit`: the form is submitted by hand (FormData plus `startTransition(() => formAction(fd))`) rather than through `<form action>`. React resets a form after its action ran, which showed the Host select as "localhost" again while the hidden host field kept `%`, so the next user was created for any host under a form that said local only.
- After a successful create the password input is cleared (`passwordRef`): the typed password is in the notice now, and it must not be left for the next user.

## `src/app/(panel)/databases/GrantForm.tsx`

### `GrantForm`

Grants MariaDB privileges, mirroring `PgGrantForm`: both the user and the database are dropdowns fed from the live lists, because granting only makes sense against things that exist (modern MariaDB errors rather than auto-creating a user on GRANT). A MariaDB "user" is a user@host pair, so picking one row carries the host too; that is what replaced the old free-text user plus host-preset fields. The selection feeds hidden inputs, so the server action's FormData contract (`user` / `host` / `database` / `privileges`) is unchanged.

- `sel` / `keyOf`: the select's value is the JSON of `[user, host]`, immune to any separator character legally appearing in a user or host name. It is not an index into `users`: a user created or dropped on this page re-renders the list, and the index then named someone else.
- `onSubmit`: submitted by hand rather than through `<form action>`. React resets a form after its action ran, which showed the first user in the User select while the hidden fields still carried the picked one, so the next grant went to a user the form did not show.

## `src/app/(panel)/databases/GrantedUsers.tsx`

### `Props`

- `revokeAction`: `revokeDbGrantAction`, `(user, host, database) => ActionResult`.

### `GrantedUsers`

The "Granted users" cell of the MariaDB databases table: one chip per user@host with db-level grants, each with a × that revokes after a danger confirm. The revoke action revalidates `/databases`, so a successful revoke re-renders the row without the chip; there is no local list state to maintain. (`GLOBAL_GRANTS_NOTE` explains that users granted globally, `ON *.*`, are not listed per database.)

## `src/app/(panel)/databases/ImportSqlForm.tsx`

### `CREATE_RE` / `USE_RE`

A client-side preview of what the agent will detect server-side: the database a `mariadb-dump` / `mysqldump` file targets, read from its header (`CREATE DATABASE` first, else `USE`). Scanning a 64 KB slice is instant and needs no round trip; the agent re-detects authoritatively over the first 256 KB before importing.

### `RESERVED_DBS`

Mirrors the agent's reserved-schema list (`information_schema`, `performance_schema`, `mysql`, `sys`, `pdns`, `mail`, `panel`) so the obvious mistake fails before a 300 MB upload, not after.

### `Props`

- `maxUploadMb`: the upload limit from Settings; the upload route enforces it too.

### `putFile`

Uses XHR rather than fetch purely for `upload.onprogress`: fetch still cannot report request-body progress, and a 300 MB upload with no feedback is indistinguishable from a hung one. Same pattern as the `/files` browser.

### `ImportSqlForm`

Uploads a `.sql` dump and restores it into MariaDB, end to end: pick a file, instant header scan (does the dump name its own database?), stream the file into Drive's `sql-dumps/` folder, an agent task pipes it through the mariadb CLI, and the live log streams below. Closing the page mid-run is safe: the task keeps going and its log lives on `/tasks`.

- `detected`: `null` = no header found (a headerless dump); `undefined` = nothing scanned yet.
- File pick: if reading the slice fails, `detected` becomes `null`; it is a preview only, and the agent re-scans server-side either way.
- `start`, step 1: ensure `drive:sql-dumps/` exists via `prepareAction` (a 409 means it is already there, which is fine).
- `start`, step 2: stream the dump into Drive through the existing upload route `/api/files/upload` (`root=drive`, `path=sql-dumps`): the one nginx location with the multi-GB body carve-out. `overwrite=1` so re-importing the same filename replaces the stale copy.
- `start`, step 3: hand off to the agent task (`importAction` with `path: sql-dumps/<file>`, and `targetDb` only when the dump names no database) and stream its log.
- Submit: dropping a database first is the one destructive path, so it is confirmed via a dialog.
- The running/finished view keeps `TaskProgress` mounted after completion so the final summary line ("Import complete: N tables ...") remains readable.
- `onComplete` on failure: the log stays visible (the error lines are in it), but the phase becomes `failed` so the page stops saying the import is still running. The route is refreshed in both outcomes; on failure because a failed import may already have dropped or created the database, and the list below should say so.

## `src/app/(panel)/databases/PgDbEditButton.tsx`

### `PgDbEditButton`

Edits a Postgres database: rename and/or change owner, with Save/Cancel in the centered `ConfirmDialog`. Only the fields that actually changed are sent to the server action, so leaving the owner on `postgres` (a reserved role the agent would otherwise refuse) is a no-op rather than an error. The owner change is database-level only (`ALTER DATABASE ... OWNER TO`); the hint spells out that existing tables keep their owner, matching pgAdmin. Names must match `IDENT_RE` (`^[A-Za-z_][A-Za-z0-9_]{0,62}$`).

- `ownerOptions`: the current owner may be a reserved role (e.g. `postgres`) that is not in the login-role list, so it is included to show as selected.
- `onSave`: when nothing changed, Save is treated as a plain dismiss.

## `src/app/(panel)/databases/PgGrantForm.tsx`

### `PgGrantForm`

Grants Postgres privileges on a database to a role. The agent's grant handler actually issues a small bundle of statements (database-level grant + schema grant + table/sequence grants + default-privilege grants), because Postgres' permission model is layered: granting on the database alone does not let the role create or query tables. Operators just see the top-level privilege choice; the cascade is implicit.

## `src/app/(panel)/databases/PgVectorButton.tsx`

### `PgVectorButton`

Per-database pgvector control shown in the Postgres databases table. Three states:

- Package not installed on the server (`available === false`): a disabled Enable button pointing at the install card; the extension cannot be created until the apt package lands. The tooltip spells out that the install card in the strip above is the way to get the package.
- Installed but not enabled on this database: an Enable button (`CREATE EXTENSION`).
- Enabled: a green badge plus Disable (`DROP EXTENSION`), behind a confirm because it can fail when vector columns still depend on it.

## `src/app/(panel)/databases/page.tsx`

### `DatabasesPage`

- `await requireSession()` is checked here, not only in the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- `dbRecipes`: pgvector is a Postgres add-on, so its card is surfaced only once Postgres itself is installed; before that the install would just fail.
- `pgRoles`, `pgDbs`, `pgvector`: Postgres state is fetched only when the engine is actually installed. Otherwise the agent's psql shell-out would 500 on every page render and pollute the audit log with spurious errors. A list that cannot be read is `ReadFailed` in its place, not an empty table.
- MariaDB engine group: every action in it (create database, create user, grant) runs against the MariaDB socket via `agent.databases.*`; the agent's error mapper parses MariaDB error codes (1007/1008/1396). The visible engine header (`EngineHeader`) is what prevents the "is this MariaDB or Postgres?" confusion the page previously had, when sections read just "Create database" with no engine cue beyond the page title.
- Create database and Import SQL dump sit side by side: `gridTemplateColumns: "repeat(auto-fit, minmax(360px, 1fr))"` drops to one column when the content area is too narrow for two roughly 360px cards (phones, split view).
- SQL dump import (`ImportSqlForm`): the whole restore path in one form. The dump streams into Drive's `sql-dumps/` via the existing `/api/files/upload` route (reusing the one nginx location with the multi-GB body carve-out), then the agent pipes it through the mariadb CLI as a background task; see `agent/src/handlers/databases.rs`, `import_sql`.
- Table `rowKey`s: rows are keyed by name, not position, in all four tables. A drop shifts the rows below, and an index key moved one row's open dialog or inline error (Revoke, Password, pgvector) onto the next one.
- PostgreSQL engine group: mirrors the MariaDB structure (create database, list databases with drop, create role, list roles with drop, grant privileges). All actions shell out to `sudo -u postgres psql` on the agent via peer auth, so no connection credentials are needed here. Layered grant model: the agent's grant handler does not only GRANT on the database (which by itself does not let the role create or query tables, a common Postgres trap); for ALL PRIVILEGES it also cascades into the public schema and existing tables/sequences; see `agent/src/handlers/postgres.rs`, `grant`.
- The Postgres databases `Table` uses `scrollX`: four columns with two button groups do not fit a phone, so the card scrolls sideways instead of running off the page.
- pgAdmin notice (when `pgadmin?.installed`): the quick-install recipe gives the `dpage/pgadmin4` container its first login (`PGADMIN_DEFAULT_EMAIL` / `PGADMIN_DEFAULT_PASSWORD` env vars in `agent/src/handlers/quick_install.rs`, `PGADMIN`). The password is generated at install and kept in the container's environment only, so the notice says where to read it. Installs from before that all got `changeme`, which is why the tone is `warn`: left in place, anyone who can reach the port owns the Postgres GUI. The intent stated in the source was to render it as a top-level alert rather than as a regular titled section card, so it does not visually duplicate the engine group above (the markup is a `styles.section` wrapper around a single alert box, with no section title).

### `EngineHeader`

A big visual divider that labels the engine each sub-section operates on. Placed at the top of the MariaDB group and again at the top of the PostgreSQL group, so the page reads as "two stacked engine apps" rather than a flat list where MariaDB-specific forms could be mistaken for Postgres ones (the actual bug the operator hit). Layout: engine icon + name + installed/not-installed pill, with the description below. It uses an `h2` so the screen-reader outline still surfaces these as primary page landmarks.

## `src/app/(panel)/domains/AddDomainForm.tsx`

### `findParentManagedZone`

Walks up the labels of `domain` and returns the first one that is already a managed zone. Same logic as `findParentManagedZone` in `src/server-actions/sites.ts`, duplicated here because that file is `"use server"` and cannot be imported into a client component. Keep the two in step.

### `AddDomainForm` props

- `prefillDomain`: if set, initializes the Domain input with this value (editable). Used by the "Set up HTTPS site" CTA on a `dnsSubdomain` row in `/domains`: it links here with `?prefill=<subdomain>` so the operator lands on a one-click-ready form. Ignored if `lockedDomain` is also set (the lock wins).
- `prefillUpstreamPort`: if set, initializes Mode = "Reverse proxy to port" and the Upstream port input. Used by the "Route subdomain" link on `QuickInstallStrip` cards (e.g. phpMyAdmin to 8081), so the operator lands on a form that only needs the subdomain typed before submit.
- `managedZones`: PowerDNS zone names already managed by the panel. Used to detect when the user is entering a subdomain of an existing zone, so the form can hint that an A record will be added in the parent zone instead of creating a new zone.
- `ipv6`: the IPv6 choice for a zone this form creates. `available` = the server has an IPv6 address; `defaultOn` = Settings > DNS & SSL > IPv6 gives new domains IPv6. When left out (an agent without IPv6 settings, or it could not be asked), there is no checkbox and the agent applies its default.

### `AddDomainForm` behaviour

- Mount effect: when the page was loaded with `?prefill`, the form is gently scrolled into view (`scrollIntoView({ behavior: "smooth", block: "start" })`) so the operator sees the pre-filled value without hunting for it. It runs once on mount (hence the `eslint-disable-next-line react-hooks/exhaustive-deps`).
- Prefill sync effect: keeps the input in step with the URL prefill so soft navigation between rows (`/domains?prefill=foo` to `/domains?prefill=bar`) actually updates the field. Without it the `useState` initializer runs once and the input stays stuck at the first mount value. Skipped when `lockedDomain` is set.
- `ipv6Default` effect: re-applies the default when it changed in Settings since this form was rendered.
- `offerIpv6`: only a zone created here takes the IPv6 choice. A name in a managed parent zone follows the parent, and an existing zone keeps its own; so the checkbox shows only when `ipv6` is known, `createDnsZone` is on, there is no parent zone and the name is not already a managed zone.
- `onSubmit`: submitted by hand rather than through `<form action>`. React resets a form after its action ran, which put the Mode select back on "Static folder" and the checkboxes back to checked while the fields below (and the state) still said otherwise, so the next submit (a retry after an error, or the next domain) sent a folder site the operator never picked.
- Hidden `ipv6` input: what the box shows is what is sent; it is `off` while the server has no IPv6 address.
- `TaskProgress` is keyed by task id, so the next domain's log starts empty instead of continuing the previous domain's.
- `onComplete`: triggers a soft `router.refresh()` so the row in the list table re-renders with the fresh `sites` row and cert status. Without it the badge is stuck on "issuing..." even though the task succeeded and the cert is already on disk. `sslReconciler` also revalidates server-side, but the operator is sitting on this page, so a client-side nudge is needed to actually re-fetch.

## `src/app/(panel)/domains/DomainDeleteButton.tsx`

### `DomainDeleteButton`

Cascade-delete button for a panel-managed domain. Opens the styled `ConfirmDialog` listing exactly what will be wiped (DNS zone and all records, apex nginx vhost, sub-site vhosts) and what will be left intact (mailboxes, DKIM keys, certs).

- Used on the `/domains` list view (apex rows where the panel manages the zone) and on the `/domains/<zone>` detail page (replacing the old `window.confirm` flow).
- `subSiteCount` lets the dialog list how many sub-sites the cascade will pull down; it is purely informational. The action itself re-queries SQLite at delete time, so a stale UI count never causes wrong behaviour.
- The action returns `{ ok: false, error }` when a step of the cascade is refused; the reason is shown in the dialog, which stays open.
- The dialog is portaled (`createPortal`): in the Domains table, the card's `backdrop-filter` would otherwise place and clip the dialog's fixed backdrop.

## `src/app/(panel)/domains/DomainsGroupedTable.module.css`

- `.apexCell` (and the domain cells): domain names never wrap. A long subdomain widens its column and the table scrolls inside its card (`Table` `scrollX="content"`).

## `src/app/(panel)/domains/DomainsGroupedTable.tsx`

### `Props`

- `scrollX`: forwarded to `<Table>`. The table scrolls horizontally inside its own card instead of pushing the page layout. Safe because the cells' dialogs and tooltips are portaled to `<body>`, out of the clip.

### `DomainsGroupedTable`

- Rows are keyed by domain, not position: collapsing a group shifts the rows below, and index keys handed one row's button state (an open confirm, a running Renew) to whichever domain moved into its slot.

## `src/app/(panel)/domains/SiteDeleteButton.tsx`

### `SiteDeleteButton`

Removes one site's nginx vhost (used as Delete, Remove from agent, Remove HTTP routing) after a confirm dialog that says what goes and what stays. The dialog is portaled to `<body>`: inside the Domains table card, whose `backdrop-filter` is the containing block of its fixed backdrop, it would be placed and clipped by the card instead of the viewport. The action returns `{ ok: false, error }` when the agent refuses; the reason is shown in the dialog, which stays open.

- `title`: the dialog heading; `"Delete <domain>?"` by default.

## `src/app/(panel)/domains/SslIssuingBadge.tsx`

The "issuing..." badge that keeps the row honest without a manual reload.

The cert is issued by an agent task; the panel's `sslReconciler` flips the `sites` row when that task settles and revalidates `/domains`, but nothing pushes that to an already-open tab. So while this badge is mounted the page is re-rendered every few seconds. As soon as the server renders a real badge (or a Retry button), this component unmounts. Each badge gives up after the reconciler's own 15 minute window, so a stuck task can never keep a tab refreshing forever; it then reads "(taking long, reload to check)".

### `POLL_MS`, `MAX_MS`, `waiters`, `wait`, `tick`

`POLL_MS = 5_000`, `MAX_MS = 15 * 60 * 1000`. All badges on the page share one timer (the module-level `waiters` set and `timer`): one `router.refresh()` per interval however many rows are issuing. With a timer each, N rows refreshed the page N times per interval, and every refresh asks the agent about every zone. `tick` drops (and marks stale) waiters past `MAX_MS`; the interval is cleared when no waiter is left.

## `src/app/(panel)/domains/SslTaskButton.tsx`

### `SslTaskButton`

Button for the SSL actions that hand back an agent task id (Renew, Issue SSL for a mail host). It runs the server action, then follows the task by polling `/api/tasks/<id>` (first after 2 s, then every 3 s) until it settles, and refreshes the page so the badge next to it shows the new expiry. A failed task surfaces its last log line inline (cut to 300 characters) instead of leaving the operator guessing. After 15 minutes it stops and points at the Tasks page.

- Poll errors are treated as transient: polling continues.
- When the action returns no task id there is nothing to wait for (already covered, or the agent answered synchronously); the page is refreshed so the row reflects whatever changed, and the action's `message` is shown as a note.

## `src/app/(panel)/domains/[domain]/EditRecordRow.tsx`

The per-record Edit control on a zone's page.

### `EDITABLE_TYPES`

`["A", "AAAA", "CNAME", "MX", "TXT", "NS", "SRV", "CAA", "PTR", "TLSA"]`: the types a record can be edited INTO. It is the agent's list minus SOA, which only the zone itself creates.

### `labelForEditing`

Converts the full FQDN stored in PowerDNS into something nicer to edit:

- `"example.com"` (apex of `example.com`) becomes `"@"`;
- `"mail.example.com"` (subdomain of `example.com`) becomes `"mail"`;
- anything else unusual is returned as the raw value (the operator can rewrite it freely).

The agent re-normalises whatever the operator types on submit, so the worst case is a round trip that is a no-op.

### `EditRecordRow`

- Phone versus desktop (`(max-width: 768px)` media query, followed live): phone = a centered modal, so the popup is reachable when the row is inside a horizontally scrolled table, where the trigger could be scrolled off screen and anchoring would put the popup anywhere. Desktop = a small popover anchored under the Edit button. The mobile modal uses `width: calc(100vw - 24px)`, `maxWidth: 420`, `maxHeight: calc(100dvh - 24px)` (same sizing as `GitStatusBadge`).
- Desktop anchoring (`useLayoutEffect`): the popover is anchored to the trigger row's bottom-right corner. It is portaled to `<body>` and uses `position: fixed` to get viewport coordinates, not parent-relative ones: `Table.wrap`'s `backdrop-filter` makes it a containing block that traps even fixed descendants mounted inside, AND `scrollX` adds `overflow: auto`, which would clip an absolute popover anyway. It opens above the row instead when it would run past the bottom of the window and there is more room above, and it never grows past the window edge on its side: when neither side has room for all of it, it scrolls inside (`maxHeight` = the room on the chosen side, after a 6 px gap and an 8 px margin). Scrolling the page closes it, so without this Save on a lower row was out of reach. The effect runs after every render while open, so an error line re-places it; the state only changes when the placement does. A resize listener re-renders to re-place it too.
- `height` uses `scrollHeight` (plus 2 for the border): the full height even while the popover is capped.
- Close handling: outside click and ESC close it. Desktop additionally closes on any page scroll, because the anchored popover cannot reliably track its trigger through the `backdrop-filter` container; a scroll inside a capped popover is ignored, as that is not the page. Mobile is a modal, so body scroll is locked instead.
- Mobile body scroll lock (`document.body.style.overflow = "hidden"`, restored on close), so the operator cannot accidentally scroll the records list behind the backdrop.
- The popover closes as soon as a save succeeds: the page revalidation triggered by `updateRecordAction` refreshes the row in place, so leaving the panel open with stale defaultValues (the inputs' `defaultValue` props still holding the pre-save record) is just visual noise.
- `onSubmit`: submitted by hand. Through `<form action>`, React reset the fields to the record's current values after a refused save, so the edit was lost and the error sat under values that were not the ones refused.
- Type `<select>`: disabled for SOA (`isSoa`), so no type is submitted and an SOA can never be retyped. The record's own type is always an option: a type missing from the list made the browser pick the first option and saved the record as an A.

## `src/app/(panel)/domains/[domain]/EditRoutingForm.tsx`

### `EditRoutingForm`

- `onSubmit`: submitted by hand rather than through `<form action>`. React resets a form after its action ran, and the Mode select (no default option) snapped to "Static folder" while the Upstream port field stayed on screen; the next Save then turned a reverse-proxy site into a static folder.
- `boundApp`: the app this domain belongs to. Static folder is then not selectable, and a changed port turns Save into "Save & restart app" with a line on what happens.

## `src/app/(panel)/domains/[domain]/Ipv6Card.tsx`

### `Ipv6Card`

The IPv6 card on a domain's page: the switch, what "on" means for the zone (its records, present or missing), whether IPv6 will work (the checks) and the agent's notes. The read does DNS lookups and takes seconds, so the page renders without it and this card asks for it once it is up; the zone list's flag (`initialEnabled`) shows the state until then.

- `initialEnabled`: from the zone list; `undefined` from an agent older than the switch.
- `switched`: counts switches that succeeded. A read that started before one holds the old state and must not replace the switch's result (`read` only applies its answer when `switched` did not change while it ran; `readSeq` also drops stale reads).
- `read` is deliberately not a transition: the switch must not wait for a slow read.
- The read effect runs once per domain (hence the `eslint-disable-next-line react-hooks/exhaustive-deps`); "Check again" reads again.
- `run`: the switch result is applied inside a transition (`startSwitch`) too, so the message, the new state and the re-rendered records table show together. `switchSeq` drops an outdated answer.
- Toggle handler: switching off always asks (confirm `"off"`). Switching on with every check ok has no question to ask and runs at once; otherwise it asks (confirm `"on"`).
- In the switch-on dialog, the "Every check passed." branch covers checks that came back while the question was open, all ok.

### `RecordList`

- A record that is present while IPv6 is off gets a `warn` badge: it is a leftover the operator should know about. Missing while on is also `warn`.

### `RemovedRecords`

The switch-off confirmation body: which records go.
