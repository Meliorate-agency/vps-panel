# Panel pages, part 3, setup wizard, API routes and shared components

This is the per-file reference for the last panel pages under `src/app/(panel)/` (tasks, terminal, users), the first-run setup wizard under `src/app/(setup)/setup/`, the route handlers under `src/app/api/` (token refresh, file download and upload, log and task streams, the MCP endpoint, the peer endpoints, snapshot downloads and pulls, the terminal exec stream), the root layout, global CSS and icon route, and the shared components under `src/components/` from `ActionForm` through `StatusBadge`. It holds what the source comments in these files used to say before they were removed from the code: purpose, the reason behind each choice, contracts with the agent and other files, exact values, failure modes and CSS reasons. `docs/INTERNALS.md` is the overview; read it first for how these pieces fit together.

## `src/app/(panel)/tasks/[id]/LiveTaskLog.tsx`

### `LiveTaskLog`

Streams a running task (through `TaskProgress`) and calls `router.refresh()` when it ends, so the page re-renders and the header badge and finish time show the result instead of staying on "running".

## `src/app/(panel)/tasks/[id]/page.tsx`

### `TaskDetailPage`

- The page is admin-only (`requireSession()` then a `role !== "admin"` refusal) because task logs can include env values and build output with secrets.
- The started time in the subtitle (and the finished time after it, when `task.finished_at` is set) is rendered with `formatTaskTs`, in the panel's time zone like the task list, not raw UTC.

## `src/app/(panel)/tasks/page.tsx`

### `TasksPage`

- Calls `requireSession()` itself, not only through the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- `listTaskDays()` returns days newest to oldest.
- `currentDay` defaults to the newest day that has tasks; on a fresh install with no tasks yet it falls back to today. A pasted URL with a future day is clamped to today.
- The day's title comes from `formatLongDay` (`lib/audit.ts`).
- `prevDay` is the next older day that has tasks.
- `nextDay` is the next newer day that has tasks, capped at today.

## `src/app/(panel)/terminal/FsTree.tsx`

A lazy directory tree rooted at `/`. It loads one level at a time (expanding a node fetches only its children, via `listDirsAction`), so opening the page never walks the filesystem. It shows directories only: it picks a working directory, it is not a file manager (that is `/files`).

### `ancestorsOf`

Every ancestor of `path`, root first: `/a/b/c` gives `["/", "/a", "/a/b"]`.

### `FsTree`

- `children` state maps a path to its child directory names. Presence of a key in the map means "loaded".
- `load`: an error from `listDirsAction` is recorded against that node in `errors` rather than failing the tree, because unreadable directories are normal (`/proc/<pid>`, mountpoints with no permission).
- The reveal effect (on `selected`): expands every ancestor of the selection and loads whichever are missing. This is what makes `cd /srv/apps` typed in the console walk the tree open. Its dependency list is `[selected, load]`; `children` and `loading` are deliberately omitted (with an `eslint-disable-next-line react-hooks/exhaustive-deps`) because including them re-runs the effect on every load completion, which re-triggers the loads it just finished.

## `src/app/(panel)/terminal/cd.ts`

### `parseCd`

Reads a bare `cd` line: the folder it names (`{ target }`), why it cannot be followed (`{ error }`), or null when the line is not a plain `cd` or carries more (`;`, `&`, `|` outside quotes) and has to run as a command. Quotes and backslashes are read as a shell reads them. A word the shell would expand (`$HOME`, a wildcard, `~name`) is refused with a sentence, because the panel cannot expand it.

### `resolveCd`

Resolves the target against the current directory. `..`, `.`, `~`, absolute and relative forms all land where a shell would put them; no argument means `/root`, `-` the folder before this one.

## `src/app/(panel)/terminal/TerminalConsole.tsx`

The terminal console: path bar, options bar (run as, env, timeout), scrollback of command blocks and the per-folder saved history pane.

### `Block`

One finished or in-flight command in the scrollback.

- `runAs`: recorded per block so the scrollback stays truthful after the picker changes.
- `dropped`: how many of the earliest lines were dropped to keep the block under `MAX_BLOCK_LINES`.

### `MAX_BLOCK_LINES`

`5000` lines kept per command. Without a cap a chatty command (`find /`, a long build, `yes`) grew the page by a DOM node per line until the tab froze.

### `appOf`

The app a path belongs to, if any: `/srv/apps/myapp/db` gives `"myapp"`. It is derived from the path (`^/srv/apps/([^/]+)`) rather than looked up, because it only needs to be right often enough to offer the env toggle: the agent skips env files that turn out not to exist, so a wrong guess costs nothing.

### `envFilesFor`

The env files to source for an app, in load order: `/etc/vps-panel/apps/<app>.env`, `/srv/apps/<app>/.env`, `/srv/apps/<app>/.env.local`. Both halves matter and neither is reachable from a plain `bash -lc`: the systemd EnvironmentFile is what the running service sees, and the project `.env*` files are what the app's own framework loads.

### `joinPastedLines`

Turns a multi-line paste into one command line. The box is a single-line input, so the browser would drop the line breaks and `cmd1<newline>cmd2` would run as `cmd1cmd2` (or `cmd1 cmd2`). Instead the non-empty lines are joined with ` && `, so they run in order and stop at the first that fails. A line ending in `\`, `&&`, `||` or `|` carries on into the next one with a space, and lines that are only a `#` comment are left out (one would comment out everything after it). The returned `lines` is how many commands came out.

### `TerminalConsole`

- Prop `users`: the Linux accounts offered in the "Run as" picker.
- `recallIndex`: where Up/Down are in this session's own command list, which is separate from the saved per-folder history on the right.
- `joinedLines`: true when a multi-line paste was joined into the box; it shows the note under the box. It is cleared whenever the box is emptied (the effect on `input === ""`) or its text is replaced.
- Unmount effect `() => abortRef.current?.abort()`: leaving the page stops the running command. The stream would otherwise keep it alive until its timeout (up to 30 minutes), with no Stop button to reach it when the page is opened again. The agent kills the command's process group when the connection closes.
- History effect on `cwd`: the saved history pane is per folder, so swapping folders swaps the list (`historyAction(cwd)`).
- Auto-scroll effect: keeps the newest output in view, but only when already near the bottom (less than `120` px from it), so scrolling up to read something is not yanked away by a chatty command.
- `run`:
  - `cd` cannot work as a real command: every run is its own `bash -lc`, so the directory would snap back immediately. A bare `cd` (or `cd <arg>`) is treated as a navigation instruction for the tree instead (`parseCd`, `resolveCd`, then `changeCwd`), which is what the operator means. The folder is asked for first (`listDirsAction`): one that cannot be opened leaves the console where it was and shows why. A `cd` chained to more (`cd /srv && ls`, a joined paste; anything containing `;`, `&` or `|`) runs as a command, because the rest is meant to run in that directory.
  - The command is recorded with `recordCommandAction` up front, before it runs, so a command that fails or gets stopped is still recallable (usually the one you most want back). A failure to record is swallowed: history is a convenience, the run never fails over it.
  - A non-OK response's body is parsed as JSON for `error`; a non-JSON error body is shown raw.
  - The response is NDJSON, one frame per line. Chunks split anywhere, so the partial tail is held in `buffer` until its newline arrives. Each chunk produces one state update, not one per line.
  - The `useCallback` dependency list includes `runAs`, `loadEnv` and `timeoutSecs` because they are read inside. Without them the callback kept the first render's values, so switching "run as" to `apps` still ran commands as root (and left root-owned build files).
- `recall`: Up/Down through this session's commands, newest first, like a shell. The next index is computed from the current one rather than inside a `setState` updater, because an updater must be pure and React may run it twice in development.
- `onPaste` on the input: a paste containing a line break is joined with `joinPastedLines` and inserted into the box; it never runs anything. The joined line lands in the box for the operator to read, and Run (or Enter) is still theirs.

## `src/app/(panel)/terminal/page.tsx`

### `TerminalPage`

`/terminal`: filesystem tree, console, per-folder history.

- `?path=` lets other pages deep-link here already pointed at a folder (an app's source dir, say); a value not starting with `/` falls back to `DEFAULT_PATH` (`/srv/apps`). From then on the tree is the source of truth for the working directory.
- `hostname` (`config.panelHost || "server"`) is rendered into the prompt so the console reads like a real one, and so it is obvious WHICH box you are typing at when several panels are open.
- The "Run as" options are `root`, plus `apps` (the account app tooling should use; see the agent's `apps::run_npm`) and any human account (`is_human`). Service users are left out: the list is for choosing a sensible identity, not enumerating `/etc/passwd`.

## `src/app/(panel)/terminal/terminal.module.css`

- `.layout`: three panes, tree | console | per-folder history (`240px minmax(0, 1fr) 260px`). The console is the only one that grows, so it gets the `1fr`.
- `.paneLeft, .paneRight`: `max-height: calc(100vh - 220px)` matches the console's height so the three panes read as one surface, and `overflow-y: auto` makes them scroll internally rather than stretching the page.
- `.optionsBar`: run as / env / timeout. It sits directly under the path bar because all four answer the same question: what exactly is about to run, and how.
- `@media (max-width: 1100px)`: stacks the panes once three columns stop fitting. The console leads, since it is what you came for; the tree and history follow it.

## `src/app/(panel)/users/AddPanelUserForm.tsx`

### `AddPanelUserForm`

Inline form for creating a new panel-login user. It mirrors the `RootPasswordForm` styling: email, password, confirm, role select and a reveal toggle. On success the form resets so the operator can immediately enroll another account without the shoulder-surf risk of a password value lingering in the field.

## `src/app/(panel)/users/AddSystemUserForm.tsx`

### `AddSystemUserForm`

Form for creating a new Linux account on the host. It posts to the server action, which calls the agent's `useradd -m` plus `chpasswd` (plus an optional `usermod -aG sudo`). On success the form resets so the operator can enroll another account without a lingering password value. It mirrors the `AddPanelUserForm` shape (two-column input rows, reveal toggle, inline notice/error) so the `/users` page reads consistently across its three sections.

## `src/app/(panel)/users/PanelUserActions.tsx`

### `Props`

- `resetAction` and `deleteAction` are bound to a specific `userId` on the page side.

### `PanelUserActions`

Renders the "Reset password" and "Delete" buttons for one panel-user row. Each button opens its own `ConfirmDialog` modal. The reset dialog embeds a fresh password form so admins can set the new value without leaving the page. The delete dialog uses the existing danger tone with a typed-confirm-style explanation but a single click to confirm, consistent with the rest of the panel's delete UX.

- `openedWith`: the result the reset dialog was opened with; `result` is only the action state when it differs from it. `useActionState` keeps the last result, so without this a second Reset password (on this user or, after a row above was deleted, on the next one) opened on the old "Password reset." and closed itself before anything could be typed.
- Success effect: after an `ok` result the dialog auto-closes after a beat (`900` ms) so the operator sees the success notice; it also clears the reveal toggle and resets the form.
- Delete: the server action calls `revalidatePath`; after it the component calls `router.refresh()` so the router swaps in the fresh server-rendered tree and the row disappears immediately.

## `src/app/(panel)/users/RootPasswordForm.tsx`

### `RootPasswordForm`

- The success effect resets the inputs after a successful save so a follow-up shoulder-surf does not catch the password sitting in the field. The server action returning `ok: true` means the new password is already live on the host.

## `src/app/(panel)/users/SystemUserActions.tsx`

### `Props`

- `resetAction` is bound to `name` on the page side.
- `deleteAction` is bound to `name` on the page side and takes a `removeHome` argument, which the dialog toggles through a checkbox. When the account is the last one that can log in over SSH it answers `needsForce`: the reason is shown and the button becomes Delete anyway (`force`).

### `SystemUserActions`

Per-row controls for a Linux user: a Reset-password dialog (sets a new password through the agent's `chpasswd` wrapper) and a Delete dialog (calls `userdel`, optionally `-r` to remove the home directory). Modelled on `PanelUserActions` so the `/users` page UX is consistent across its panel-users and Linux-users tables.

- `openedWith`: same reason as in `PanelUserActions`. `useActionState` keeps the last result, so without it a second Reset password (this user or, after a row above was deleted, the next one) opened on the old "Password reset." and closed itself before anything could be typed. The success auto-close is also `900` ms.

## `src/app/(panel)/users/page.tsx`

### `UsersPage`

- Calls `requireSession()` itself, not only through the `(panel)` layout: a client-side navigation renders the page without re-running the layout.
- `sshConfig` (`agent.ssh.getConfig()`): live sshd state is read so the SSH notice reflects what is actually configured right now, not a stale "install.sh disabled SSH password" assumption that becomes wrong as soon as the operator flips the Settings > SSH server toggles.
- `humanLinuxUsers` / `serviceLinuxUsers`: the agent's list is split into human accounts (root plus UID >= 1000, the agent's `is_human`) and the rest (service users like `www-data`, `redis`, `postgres`). Only the human group renders Reset/Delete actions; service users are read-only so an accidental click cannot break a system service. When the list cannot be read, `ReadFailed` stands in its place.
- Panel users `<Table rowKey>`: rows hold dialog state, so they are keyed by user id; the state stays with its user when a row above is added or deleted.

## `src/app/(panel)/users/users.module.css`

- `.cardHead`: the card header, what the table is, with its "add" button on the right.

## `src/app/(setup)/setup/Wizard.tsx`

The first-run setup wizard (client component) and its step components.

### `Props`

- `installedApps`: the quick-install slugs already installed when the wizard loaded.
- `sshConfig`: the live sshd settings; `null` when they could not be read.
- `rootKeyCount`: the number of SSH keys in root's `authorized_keys` that open a shell (`KeyRow.opens_shell`, a cloud image's notice key does not) and have no private half on this server, `null` when they could not be read (the step says so).
- `tailscale`: Tailscale's phase and tailnet IP while it is installed, else `null`.
- `passwordChanged`: this admin already changed their password (there is an ok audit row; see `page.tsx`).

### `Wizard`

- `prev` (Back) follows `SETUP_STEPS` (through `props.steps`), so reordering the steps in `steps.ts` is enough.

### `ServicesStep`

- An empty list means the services could not be checked: it is said so, and never counts as all healthy. A Re-check that fails empties the list, so an old good answer does not stay on screen.
- `repairDone`: the repair task whose end `TaskProgress` has reported. Until then the task counts as running (`repairRunning`): the action returns as soon as the agent accepts the task, and a second Install pressed meanwhile used to run a second apt alongside it.
- The refresh effect polls `refresh` every `4000` ms only while a repair task is in flight, so freshly installed services flip to healthy without the operator having to hit the button. It used to keep polling for as long as the step stayed open.

### `SecurityStep`

- `allJails` (`["sshd", "postfix-sasl", "dovecot"]`) mirrors `KNOWN_JAILS` in `agent/src/handlers/firewall.rs`; keep the two in step.

### `SshLoginSetup`

SSH login in the wizard. The install leaves password and root login on (servers are often provisioned without a key); here the suggested setting is off: password login off, root by key only. Nothing changes until the operator applies it, and Settings > SSH server can turn it back on.

### `AppsStep`

- `ts`: when Tailscale is installed from this step it has no card from the server until the `router.refresh()` lands, so a missing card is treated as `{ phase: "needs_login", ip: null }`: a fresh install waits for its login.
- `installed`: apps already installed when the step loaded, plus those whose install task from this step finished successfully. Those rows show "Installed" instead of an Install button.
- `finished`: the outcome per install task id, filled in when `TaskProgress` reports the end.
- `busy`: one install at a time, because installs share apt/docker and would trip over each other.
- `onInstallDone`: on a successful `tailscale` install it calls `router.refresh()`, because Tailscale's phase comes from the server (the setup page).

### `PasswordStep`

- `changed` starts from `alreadyChanged`, which comes from the server, so a reload after the change still lets Finish through.

## `src/app/(setup)/setup/catalog.ts`

### `SETUP_APP_CATALOG`

The subset of the agent's `quick_install::RECIPES` surfaced during first-run setup. The wizard hands the slug straight to the agent's `/quick-install/{slug}` endpoint, so each entry here must match an existing recipe slug.

## `src/app/(setup)/setup/layout.tsx`

### `SetupLayout`

- Non-admins get a refusal instead of the wizard: the wizard reads the SSH server settings and key counts and its steps are admin actions, so nothing here is for a user account.

## `src/app/(setup)/setup/page.tsx`

### `SetupPage`

- `passwordChanged`: the Password step only lets Finish through once the installer's password was changed. Remembered by the browser alone, a reload forgot it. Every successful change writes an ok `password.change` audit row for the user (`changePasswordAction`; audit rows are never deleted), so the page looks for one. Comparing the stored hash with `ADMIN_INITIAL_PASSWORD` would not do: that only seeds the first admin, so for anyone else it would read as "changed".
- `tailscale`: as on `/apps`, only the phase and the tailnet IP reach the client (`tailscaleCard`); the Tailscale dialog fetches the login link itself, admins only.

## `src/app/(setup)/setup/steps.ts`

### `SETUP_STEPS`

Order: `welcome`, `acme`, `hostname`, `services`, `nameservers`, `security`, `apps`, `password`. `"acme"` comes before `"hostname"`: the hostname step can issue the panel's certificate, and Let's Encrypt registers with the SSL contact email.

## `src/app/api/auth/refresh/route.ts`

### `POST`

Exchanges the refresh cookie for a new access/refresh pair.

- TOTP: a session that still owes its TOTP code (`payload.needsTotp`) never turns into a full one here: the new pair carries `needsTotp` forward. If two-factor was switched off meanwhile (the agent's password reset clears it), the password that opened this session may be the old one, so the answer is 401 "sign in again".
- `remember`: Remember-me is carried forward across the refresh cycle. Without this the first refresh after a remembered login would silently downgrade the 30-day cookie (`REMEMBER_TTL_SECONDS`) back to the configured `panel.session_ttl_minutes` default.
- `family`: the new pair belongs to the same sign-in, so signing out reaches it. Rows from before session families existed (`family` null) start one here with a fresh `randomUUID()`.
- Single use: a refresh token is good for one exchange. The transaction claims it (`UPDATE sessions SET revoked = 1 WHERE jti = ? AND revoked = 0`) only if it is still unrevoked, in the same transaction as the inserts, so two refreshes sent at once with the same cookie cannot both mint a new chain: the second gets 401. The keep-alive ignores that 401; the first one's cookies are already in the browser.

## `src/app/api/files/download/route.ts`

### `GET`

Streams a file out of the agent to the browser. A plain server action cannot do this: action results are serialised, so a 2 GB video would have to be materialised in memory first. This route proxies the agent's response body straight through instead.

- All the path safety lives in the agent (`files::download`): it canonicalises the leaf as well as the parent so a symlink cannot read out of the root, and refuses protected paths. This route only checks the session (it rejects an unauthenticated or pre-TOTP session with 401 and a non-admin with 403) and relays.
- An agent status of 400 or more: error bodies are small JSON, so they are buffered and relayed, so the message reaches the UI instead of an opaque status code.

## `src/app/api/files/upload/route.ts`

### `POST`

Streams an upload through to the agent.

- The request body is the file's raw bytes: the client sends the File object directly, no multipart wrapper. That keeps the bytes flowing browser to panel to agent to disk without any hop calling `formData()` and buffering a multi-GB file in memory. The filename rides in the query string (`root`, `path`, `name`, `overwrite=1`).
- `src/proxy.ts` does not match this route (it would keep only the first 10 MB of the body), so the Origin check (`originRefusal`) is made here, first.
- The size limit is the operator's (Settings > Panel > Uploads, `lib/uploadLimit`, `uploadLimitMb()`) and is enforced here: up front from `Content-Length` (413 `tooLarge`), and by counting the bytes as they pass (the `counter` Transform). An upload stopped midway reaches the agent as a broken stream, which the agent discards instead of saving what arrived. Free-space checks and the temp-file-then-rename dance are the agent's job (`files::upload`).
- `Expect: 100-continue`: the agent refuses an upload it will not take (the name exists, the disk is nearly full, a protected folder) before it reads any of the body. The body is therefore announced with `Expect: 100-continue` and sent only once the agent asks for it (`upstream.once("continue", send)`). Sent straight away, the bytes written after such an answer failed with EPIPE, and that error could win the race against the answer: the operator read "upload stream failed: write EPIPE" in place of the reason.
- Once the body is on its way the agent can still stop (the disk fills up, the agent restarts). Its answer is shown when one arrives. When the connection just breaks, the operator gets a sentence that says so and names the likely causes (`broken`).
- `stopped`: why the panel stopped the relay, when it did (over the limit, cut short). That is the answer, not the error the broken stream then causes on the agent side; `finish` resolves with `stopped` when set.
- `answering`: the agent has started to answer. Its answer is the result, not the error of the body still being written to it.
- `counter.flush`: a body that ends before its `Content-Length` must not be saved as the whole file; it stops with 400 "the upload was cut short: X of Y bytes arrived".
- Response `end`: when the agent refused before the body was asked for (`!sending`), nothing was sent, so the route lets go of the agent connection (`upstream.destroy()`) and of the browser's upload (`req.body.cancel()`).
- Response `error`: an answer that breaks off still carries the agent's status (a status under 400 becomes 502; an empty body becomes "the agent's answer was cut off").
- `broken` / `browserFailed`: used when the relay broke while the file was on its way and the agent gave no answer of its own (when it does, that answer is shown). Which side broke decides what to say: a browser-side failure is 400 "the upload was cut short: the connection from the browser closed after N MB"; otherwise 502 naming a full disk or an agent restart (a panel update restarts it), saying the file was not saved and to check free space on the Dashboard. The socket error itself ("write EPIPE", "socket hang up") says nothing an operator can act on. `mb()` shows one decimal under 10 MB.
- `send`: `Readable.fromWeb` bridges the web ReadableStream to a node stream so it can be piped without ever being fully realised. On any error `pipeline` destroys the agent request mid-body.
- `unasked`: the agent asks for the body within milliseconds. Should the Expect go unanswered, the body is sent anyway after `3000` ms, as it always was.
- Audit: `files.upload` records the path (`root:path/name`), never the contents, because an uploaded file may be anything. An error message is cut to 300 characters.

## `src/app/api/logs/[unit]/stream/route.ts`

### `GET`

Server-sent event stream of a unit's log, relayed from the agent's `/logs/<unit>/stream?lines=` (default `200` lines).

- Rejects both unauthenticated and pre-TOTP (`needsTotp`) sessions. Pages and server actions redirect `needsTotp` sessions to `/totp`, but these API routes are a separate surface: without this check a password-only session could stream live logs or read tasks before completing 2FA, defeating the second factor for the read/stream API.
- Admins only (403 otherwise): logs can carry mailbox usernames, client IPs, env values and build secrets, like everything else that exposes the server.
- `upstream` holds the agent request so the stream's `cancel()` (a closed browser tab) can end it. Without `cancel()` every log view left an agent connection and a `journalctl -f` running on the server.
- On an agent error status the route sends `event: error` with `data: agent <status>`, closes, and calls `res.resume()` to discard the error body, or the agent connection stays open.
- `enqueue` after the controller has closed throws; that is swallowed. The `close()` on the agent's `end` and the `error()` on an agent or request error are wrapped the same way, since they too throw only on an already-closed controller.

## `src/app/api/mcp/route.ts`

The MCP (Model Context Protocol) server endpoint. External AI clients (Claude Desktop, Cursor, custom GPTs and so on) POST JSON-RPC 2.0 messages here. The route implements the subset of the MCP spec needed for tool exposure:

- `initialize`: protocol handshake.
- `tools/list`: enumerates `src/lib/mcp/registry.ts`.
- `tools/call`: dispatches into the matching `Tool.call`.
- `ping`: cheap liveness.

Auth is a bearer token in the `Authorization` header, matched against the MCP keys stored by `lib/mcpToken.ts` (or `MCP_TOKEN` from `.env` while no key exists). No key configured gives 503; a wrong header gives 401. `toolAllowed` decides which tools the key sees in `tools/list` and may call: a read-only key gets only `READ_ONLY_TOOLS`, and any tool turned off for the key is left out of the list and refused on call with `-32600` ("<tool> is turned off for this MCP key"). Requests are rate-limited per client address, and an address that keeps sending wrong tokens is refused for a while.

Errors follow JSON-RPC 2.0 conventions: `-32700` parse error, `-32600` invalid request, `-32601` method not found, `-32602` invalid params, `-32603` internal error (`ERROR_CODES`). Tool-call failures are returned as `result.isError: true` with the error message in the text content, per the MCP spec: they are successful JSON-RPC calls that surface a logical failure to the AI.

Audit: every tool call (and every refused one) writes an audit-log row with `actorId: null` and `message: "via=mcp ip=<client> key=\"<key name>\" scope=<scope>"`.

### `answer`

Runs one message of the request. One that is not a JSON object is answered with a `-32600` error, and an error thrown by a request becomes a `-32603` error for that request only, so the rest of a batch is still answered.

### `MAX_BATCH`

`20`: the most JSON-RPC requests one batch may hold (see `POST`).

### `clientIp`

nginx sets `X-Real-IP`; the panel only listens on 127.0.0.1, so that header is the real client address. Falls back to the first `X-Forwarded-For` entry, then `"unknown"`.

### Rate limits (`REQUEST_WINDOW_MS`, `MAX_REQUESTS`, `FAILURE_WINDOW_MS`, `MAX_AUTH_FAILURES`)

Per client address, kept in this process (`requestWindows`, `failureWindows`): at most `120` requests per `60_000` ms window, and an address with `10` auth failures within `10 * 60_000` ms (10 minutes) gets 429 until its window passes.

### `serializeToolsForList`

Converts the registry's tools to the MCP `tools/list` shape: drops the implementation and any internal flags (`sensitive`) that are not part of JSON Schema. A `read` scope sees only `readOnly` tools.

### `dispatch`

- Malformed JSON-RPC (not `jsonrpc: "2.0"` or no string `method`) is rejected with `INVALID_REQUEST`, except notifications (no `id`), which are tolerated: no reply (`null`).
- `initialized` / `notifications/initialized`: the client-sent notification confirming the handshake. No response.
- Tool success: per the MCP spec tool results are an array of content blocks. The JSON-stringified return value is always wrapped in a single text block so AI clients can read it as JSON or display it as-is.
- Tool failure: a successful JSON-RPC response with `isError: true`, so the AI client can see "this tool didn't work" and react.

### `POST`

- Batches: per JSON-RPC 2.0, a batch is an array of requests. MCP rarely uses them but the shape is handled for compatibility: dispatch each, drop the nulls (notifications), return what is left as a single array.
- `MAX_BATCH`: the rate limit counts HTTP requests, so a batch of thousands of tool calls passed as one of the 120 a minute and kept the agent busy for hours. Real clients send a handful at most, so a larger batch is refused.
- An all-notifications batch gets no response body (204), per the spec.
- A single notification gets 204 with no body, per the spec.

### `GET`

`GET` on the same endpoint is reserved by the MCP Streamable HTTP transport for server-initiated event streams. Nothing is pushed yet, so after auth it answers an explicit 405 (`Allow: POST`), which lets compliant clients know not to retry.

## `src/app/api/peer/heartbeat/route.ts`

### `POST`

`POST /api/peer/heartbeat`: another member's ping (every 10 s), signed with its key. It carries its name and stats; the answer carries this server's, plus the signed member list when the sender's is older.

- `readSignedRequest(req, 600)`: every member pings every 10 s, which is 6 a minute per network it shares; the per-minute limit is `600`.
- Unknown network: this is a network this server owned and deleted, and a member that was offline at the time keeps pinging. It gets 404 with the last member list (`dissolvedNotice`), which says dissolved and carries this server's signature, and drops the network.
- Sender not a member: a server the owner removed keeps pinging until it hears. When this server is the owner it answers 403 with a signed notice naming the sender's key (`removalNotice`, not the member list), and the sender drops the network. A server that is not the owner answers a plain 403 "not a member of this network".

## `src/app/api/peer/identity/route.ts`

### `GET`

`GET /api/peer/identity?c=<challenge>`: this server's public key, signed over the challenge (`identityMessage(c)`). A network's owner calls it on a server that asks to join, to check that the address it gave leads back to its key. It is public: the `/api/peer/` routes skip the panel access list (servers in a network reach each other from anywhere) and authenticate by signature instead. Limited to `60` requests per `60_000` ms per address; the challenge must match `^[A-Za-z0-9_-]{16,64}$`.

- The answer carries the key alone (`{ v: 1, key, sig }`): the name and anything else stay for the network's members.

## `src/app/api/peer/join/route.ts`

### `POST`

`POST /api/peer/join`: a server joins a network this server owns, with a one-time join code. The request is signed with the joining server's key; before adding it, this server fetches `/api/peer/identity` at the address it gave (`fetchIdentity`) and checks that it answers with the same key. The answer is the new member list, signed with the owner key the joiner pinned from the code. A member moving to a new address comes through here too, without a code. Limited to `20` join attempts per `10 * 60_000` ms per address (429 "too many join attempts"), on top of `readSignedRequest(req, 60)`, the per-minute limit on the signed request itself.

- `existing`: a member already in the network needs no code: it is moving to a new address (its panel's host name changed), and it is checked like a join below.
- After the identity fetch, `existing` is checked again (`readdressMember` returning false gives 403): a member removed during the wait stays out. For a new member `claimInvite` claims the code only now, so a code used or expired meanwhile is refused.

## `src/app/api/peer/leave/route.ts`

### `POST`

`POST /api/peer/leave`: a member leaves a network this server owns. The request is signed with the leaving server's key, so only it can take itself out. Limit `60` per minute.

## `src/app/api/peer/roster/route.ts`

### `POST`

`POST /api/peer/roster`: the network's owner hands over a new member list right after a change (a join, a removal, a leave, the network deleted). It is taken (`takeRoster`) only when the pinned owner key signed it and it is newer. Limit `120` per minute.

## `src/app/api/server-snapshots/[name]/download/route.ts`

### `handle` (shared by `GET` and `HEAD`)

Downloads a server snapshot (Backups > Server snapshot). Admins only: the file holds every database, mailbox and secret of the server, encrypted with the passphrase chosen when it was made. Resumable (`Range`, `If-Range`, through `relaySnapshotFile`).

- One audit row per download, not per resumed piece of it: the row is written only for a `GET` with no range or a range starting at `bytes=0-`.

## `src/app/api/snapshot-pull/[id]/route.ts`

Refuses links whose bundle is `xfer-…`; those go through `/api/transfer-pull/` ([panel-transfer.md](panel-transfer.md)).

A server snapshot pulled by another server with a one-time link (Backups > Server snapshot > Link). Public: nginx lets this exact path through from any address, past Settings > Panel access, so a freshly installed panel elsewhere can fetch the file directly. Every request carries the link's secret (`Authorization: Bearer`) and the pulling server's client id (`X-Snapshot-Client`, matching `CLIENT_ID`, `^[A-Za-z0-9_-]{16,64}$`); the first one binds the link.

- `HEAD`: size, sha256, format and panel commit (the `X-Snapshot-*` headers from `snapshotHeaders`), before any byte moves.
- `GET`: the file, with `Range` so a broken transfer resumes.
- `DELETE`: "done": the link closes (`completeLink`).

### Constants

- `PER_MINUTE` (`60`): requests per minute from one address; a resuming client retries.
- `MAX_SERVED_FACTOR` (`3`): how much one link may serve, in multiples of the file; past it the link answers 410.
- `COUNT_STEP` (`64 * 1024 * 1024`): `bytes_served` is written in steps of this, and at the end (`onEnd`).

### `authorize`

- An unknown link and a wrong secret look the same from outside: both answer 404 "no such link".

## `src/app/api/tasks/[id]/route.ts`

### `GET`

One-shot JSON state of a task. It is the fallback surface for `TaskProgress` when the SSE stream dies (connection drop, or the proxied agent stream errored): the client polls this until the status is terminal instead of sitting on "pending" forever. It reads through the agent's `GET /tasks/{id}`, which serves finished tasks from the persisted DB row.

- Admins only (403 otherwise), after rejecting unauthenticated and pre-TOTP sessions: logs can carry mailbox usernames, client IPs, env values and build secrets, like everything else that exposes the server.

## `src/app/api/tasks/[id]/stream/route.ts`

### `GET`

SSE stream of a task, relayed from the agent's `/tasks/<id>/stream`. Admins only (403 otherwise), after rejecting unauthenticated and pre-TOTP sessions, for the same reason as the task and log routes: logs can carry mailbox usernames, client IPs, env values and build secrets.

### `proxySse`

- Like the logs stream route, the stream's `cancel()` ends the upstream request when the browser goes away, instead of leaking an agent connection per view.
- On an agent error status it sends `event: error` / `data: agent <status>`, closes, and discards the error body with `res.resume()`, or the agent connection stays open.
- `enqueue`, `close` and `error` on the controller are wrapped in `try`: they throw only when the controller is already closed, and that is ignored.

## `src/app/api/terminal/exec/route.ts`

### `POST`

Runs one shell command (for the Terminal page) and streams its output back as NDJSON. A server action cannot do this: its result is serialised once at the end, so output would only appear after the command finished. This route proxies the agent's streaming body straight through instead.

- The audit row is written BEFORE the command is dispatched, deliberately. A command that reboots the box, kills the panel, or fills the disk would never come back to write its own record afterwards, and that is exactly the command you would want a record of.
- `envFiles`: env files are paths, so they get the same treatment as any other path the browser supplies: absolute only, no `..` traversal, at most `8`. The agent skips missing ones, but it will happily source anything it is handed, and sourcing a file is executing it, so the panel decides the list, not a crafted request.
- `relayBody(res, () => upstream.destroy())`: when the operator hits Stop or closes the tab, closing the connection reaches the agent, which drops the response body and kills the command's whole process group.

## `src/app/globals.css`

The global stylesheet: the palette tokens on `:root`, base element styles, one global keyframe and the touch-screen field size.

### `:root` palette

- Everything from `--bg` down to `--shadow-glow` is DERIVED from a single accent colour and is overridden per install by an inline style on `<html>` (see `src/lib/theme.ts` and `src/app/layout.tsx`). The values here are the shipped "Bolt Purple" default; `deriveTheme("#b537f2")` reproduces every one of them byte-for-byte, so this block and the theme module cannot drift.
- The block is kept anyway: it is what renders if the inline style is ever absent (a global error boundary, a build-time snapshot), and it documents the default without a lookup.
- `--bg-elev` (`#140e24`): opaque, and equal to `--bg-elev-solid` on purpose. It used to be `rgba(20, 14, 36)` with no alpha channel, which browsers drop entirely, so surfaces that asked for it rendered transparent.
- `--accent-fg`: legible foreground for text sitting ON an accent fill. White for the dark accents, near-black for pale ones; chosen per accent in `theme.ts`.
- `--scrim`: the backdrop behind modals and portaled popovers.
- `--wash-1` (`0.22`) / `--wash-2` (`0.14`): the strength of the two ambient washes on `<body>`. They have their own tokens because the wash is the biggest single source of ambient chroma in the panel (saturated colour spread across the whole viewport), so turning it down is most of what the theme's "glow" dial does.
- The tokens in the group after `--wash-2` (separated by a blank line; the source used to head it with a "not themed" divider): `--danger`, `--danger-bg`, `--danger-border`, `--warn`, `--ok`, then `--radius`, `--mono`, `--sans`. They are NOT themed: danger / warn / ok carry meaning, not identity, and must stay red / amber / green whatever the operator picks.

### `@keyframes vps-gsb-fadein`

Backdrop fade for portaled mobile modals (currently `GitStatusBadge` on `/apps`). It is used inline-styled there to avoid threading another CSS module through the portal; the keyframe is global so referencing it as a value works.

### `@media (pointer: coarse)` fields

iOS Safari zooms the whole page in when a field whose text is under 16px gets focus, and stays zoomed. The panel's fields are 13px (some set it inline, for example the env file editor), so on a phone every one of them did that. On touch screens all fields (`input`, `select`, `textarea`) are 16px, with `!important` because several set their size in a style attribute. Mouse-driven screens keep the denser size.

## `src/app/icon/[stops]/route.ts`

### `GET`

The browser-tab icon, in the operator's accent colour. The three gradient stops are in the path (`/icon/<glow>-<accent>-<deep>.svg`, matched by `STOPS_RE`: six hex digits each, the decoded name lowercased before the match) rather than read here, so saving a new theme changes the URL: browsers cache a favicon hard, and a fixed path would keep showing the old colour until the cache was cleared. The root layout builds the URL from the derived theme, and each colour's icon is then immutable.

- A stray `%` (`/icon/%zz`) that fails `decodeURIComponent` is not an icon either: 404. It used to answer 500.
- The SVG is the same mark as `components/BoltMark` and the sidebar logo.
- `cache-control: public, max-age=31536000, immutable`: the colour is in the URL, so this file never changes.

## `src/app/layout.tsx`

### `iconHref`

Returns `/icon/<glow>-<accent>-<deep>.svg` for the current theme (`accentGlow`, `accent`, `accent2` of `deriveTheme(getThemeConfig())`, without `#`, lowercased).

### `generateMetadata`

The tab icon follows the operator's accent: the colour is in its URL, so a theme change points the browser at a different file instead of leaving a cached favicon in the old colour behind. The tab name is Settings > Appearance's (`getTabTitle()`); a page with its own title shows `"<title> - <name>"`.

### `RootLayout`

- `await connection()`: every page is rendered for its request, the built-in "not found" page included (the one page Next would otherwise build once, ahead of time). The scripts Next emits carry the nonce of that request's Content-Security-Policy (`src/proxy.ts`); a page built ahead of time has none, and the browser would refuse all of its scripts.
- The accent-derived palette (`themeVars(...)`) rides on `<html>`'s `style` attribute rather than a `<style>` block: an inline style always outranks the `:root` defaults in `globals.css`, whichever order Next flushes the stylesheet link and the markup in. See `src/lib/theme.ts`.

## `src/components/ActionForm/ActionForm.tsx`

### `Outcome`

What the action hands back: nothing, or its `{ ok, error }` result.

### `ActionForm`

A `<form>` around one bound server action that takes no fields (Restart, Adopt, Renew, Unban, and so on). The action reports a failure by returning `{ ok: false, error }` and the message is shown next to the button: an error thrown by a server action has its message replaced by Next in a production build, and ends up on the page's error screen. The children are the submit button (`PendingButton`, `ConfirmSubmitButton` or a plain one) and whatever else the form showed before.

## `src/components/ConfirmDeleteButton/ConfirmDeleteButton.tsx`

### `ConfirmDeleteButton`

Reusable styled "delete with confirmation" button. It renders a danger button that opens the centred `ConfirmDialog` instead of firing a bare `<form>` submit, so destructive actions (drop database, drop user) always pass through an explicit, dismissable confirmation.

- `action` is a (bound) server action; the page passes for example `deletePgDatabaseAction.bind(null, name)`. It reports a refusal by returning `{ ok: false, error }`: the message is shown inline in the dialog, which stays open so the operator can read it and retry or cancel. A thrown error is shown the same way, but Next replaces its message in a production build, so an action returns the text it wants read. An action that returns nothing is taken as done.
- It mirrors the `DomainDeleteButton` pattern but is engine/resource agnostic: the caller supplies the title, body copy and labels.

## `src/components/ConfirmDialog/ConfirmDialog.module.css`

- `.backdrop`: `height: 100vh` then `height: 100dvh`. On iOS Safari `100vh` includes the collapsible address bar height, so it can be bigger than the actually visible area; `100dvh` tracks the real visible viewport, and browsers that do not support `dvh` fall back to the `vh` value.
- `.backdrop` `overflow-y: auto`: lets the backdrop itself scroll if the dialog is taller than the viewport. Defensive: the dialog also has its own overflow; this is the outer safety.
- `.closeBtn`: the top-right close button that is always reachable, however tall the dialog grows. It sits over the title row; the title's own padding ensures it does not overlap text.
- `@media (max-width: 768px)`:
  - `.backdrop`: on phones the BACKDROP owns the scroll, not the dialog. iOS Safari's `100vh` includes the collapsible address bar, and `dvh` is not supported on iOS < 16.4, so any `max-height: calc(100vh - X)` on the dialog can let it grow past the actually visible viewport, hiding the bottom with no way to reach it. Letting the dialog be its natural height and having the backdrop scroll (its `position: fixed; inset: 0` plus `overflow-y: auto`) sidesteps the whole viewport-unit mess. `align-items: flex-start` (instead of `center`) is critical: with `center` the dialog stays centred and any overflow cuts off the top edge, which the user can never reach because flex centring does not scroll up. `flex-start` anchors it to the top so all overflow lands at the bottom, reachable by scrolling.
  - `.dialog` `max-height: none; overflow: visible`: drops the desktop max-height and overflow; the backdrop is the scroll surface now and the dialog just grows to its content.
  - `.dialog` `margin-top: 6px`: a tiny gap from the top of the viewport so the iOS dynamic island / status bar does not touch the close button.
  - `.dialog` `margin-bottom: 24px`: when content overflows and the user scrolls to the bottom of the dialog, the last button is not flush against the safe area / home indicator.
  - `.title` `padding-right: 36px`: the title sits to the LEFT of the close button; the space is reserved so they never overlap on narrow viewports.

## `src/components/ConfirmDialog/ConfirmDialog.tsx`

### `Props`

- `hideActions`: suppresses the built-in Cancel/Confirm action row. Use it when the dialog displays a streaming task or some other in-progress UI that needs to own its own controls (for example a "Close" button only enabled after the task settles).
- `lockDismiss`: blocks ESC and backdrop-click dismissal (and hides the close button). Set it true while a destructive background task is mid-flight so the user cannot accidentally close the dialog before the task finishes.
- `wide`: `760px` instead of `560px` max width, for dialogs that hold a whole screen's worth (the Tailscale dialog).

### `ConfirmDialog`

- `onCancelRef`: the latest `onCancel` is kept in a ref so the key/scroll-lock effect does not list it as a dependency. Callers pass an inline arrow (a new reference every render), and re-running that effect on every render also re-ran the focus call, which stole focus from inputs in the dialog on each keystroke.
- Focus effect: focuses the confirm button when the dialog OPENS (deps `[open, hideActions]`; skipped when `hideActions` hides that button), not on every render.
- Key effect: ESC to dismiss (unless `pending` or `lockDismiss`) plus a body scroll lock (`document.body.style.overflow = "hidden"`, restored on close) while open. It depends only on values that genuinely change the behaviour (`open`, `pending`, `lockDismiss`); `onCancel` is read through its ref.
- `canPortal`: the dialog is rendered into `<body>` with a portal. Cards, table wrappers and the quick-install cards blur their background (`backdrop-filter`), which makes them the containing block of a fixed-position descendant: a dialog opened from a table row or a card was sized and clipped to that card instead of the viewport. `canPortal` (a `useSyncExternalStore` with a no-op subscribe) is false on the server and while hydrating, so the markup still matches.
- The close button in the top-right is a safety net. On mobile (especially iOS Safari) the dialog can fill the visible viewport when the address bar is expanded, leaving no backdrop area to tap for dismissal; this button is always reachable inside the dialog itself. `lockDismiss` honours the same gate the backdrop click does (the button is not rendered).

- `pressedBackdrop`: a click on the backdrop closes the dialog only when the press began there too, so selecting text in a field and letting go outside does not close it.

## `src/components/FormDialogButton/FormDialogButton.tsx`

### `FormDialogButton`

A button that opens a form in the panel's dialog instead of keeping that form open on the page (Add panel user, Add Linux user, root's password). The form owns its own submit and messages, so the dialog shows no action row and stays open after a save until it is closed. It is portaled to `<body>`: cards and table wrappers blur their background (`backdrop-filter`), which would otherwise trap the fixed-position dialog inside the card it was opened from.

## `src/components/FormDialogButton/dialogBusy.ts`

### `useDialogBusy`

A form inside `FormDialogButton` reports that it is saving; the dialog cannot be closed until it is done, so the answer (a generated password, an error) is not lost.

## `src/components/HealthChart/HealthChart.module.css`

- `.grid`: the line at half of the chart's range, so the line's height reads as a level.

## `src/components/HealthChart/HealthChart.tsx`

### `HealthChart`

A live line for one number, sampled every `intervalMs` (default `2000`). The top of the chart is `scaleMax` when given (memory: 0..100%), else a round number a bit above the highest sample so far (`niceMax`). It used to scale to the highest sample exactly, which pinned that sample to the very top: a steady value (memory sitting at 35%) drew a straight line along the top edge and looked like a pegged meter.

- Prop `max` (default `60`): how many samples to keep.
- Prop `scaleMax`: a fixed top of the chart. Left out, the top is a round number above the peak.
- Sampling: the next sample is asked for only after the last one came back (`tick` re-arms a `setTimeout`), not on a fixed interval. Server actions run one at a time, so a fixed interval queued a call every tick while a slow one (or the dashboard's folder measurement) was running, and the backlog kept delaying every other action, also on the next page after leaving this one. A failed fetch is skipped; the next tick still runs. `null` (or a failed fetch) adds no point and shows "No reading" until a value comes again.
- The SVG draws a half-scale line (`y(top / 2)`, class `.grid`) so the height of the line means something.

### `niceMax`

1, 2 or 5 times a power of ten, at or above `v` with a little headroom (the target is `v * 1.15`). A non-finite or non-positive `v` gives `1`.

## `src/components/InfoTooltip/InfoTooltip.module.css`

- `.tooltip`: portaled to `<body>`; `left`/`top` are the icon's centre and top (or bottom, with `.below`) in viewport coordinates.
- `.tooltip::after`: the arrow points at the icon even when the bubble was pushed in from the viewport edge (`--arrow-dx`).

## `src/components/InfoTooltip/InfoTooltip.tsx`

### `Props`

- `text`: the tooltip body. Plain text; keep it under about 200 characters for readability.
- `label`: optional aria label override; defaults to "More info".

### Constants

- `FLIP_BELOW_PX` (`140`): below this distance from the top of the viewport the bubble opens below the icon, because there is no room for it above.
- `EDGE_PX` (`150`): half the bubble's max width plus a margin, so it stays on screen.

### `InfoTooltip`

Inline info icon (the circled "i") with a hover/focus tooltip. The bubble is portaled to `<body>` at fixed coordinates, so a table card that scrolls sideways (and clips whatever sticks out of it) cannot cut it off. It closes on any scroll, since fixed coordinates would no longer match the icon.

## `src/components/SectionTitle/SectionTitle.module.css`

- `.icon::before`: an invisible 12px ring around the 16px icon, so it is easy to tap on a phone.
- Hover colour only applies under `(hover: hover)`, so the icon does not stay highlighted after a tap on iOS; `.iconOpen` marks it while the details are shown.

## `src/components/SectionTitle/SectionTitle.tsx`

### `Props`

- `title`: the heading text.
- `children`: the section's description. When given, an "i" button sits next to the title and toggles it open in a box under the heading; any JSX works (code spans, links). Without it only the heading renders.
- `as`: `h2` (default) or `h3`.
- `style`: passed to the heading.

### `SectionTitle`

Section card heading used across Settings. The gray description used to sit under every title; it now stays hidden until the "i" is clicked or tapped, and a second click hides it. Click, not hover, so it works the same on touch screens, and inline rather than a floating bubble, because the descriptions are long.

## `src/components/QuickInstallStrip/N8nSettings.tsx`

### `Props`

- `autoCheck`: whether the page-load Docker Hub probe for a newer n8n image is on. It is a panel-side preference (not container env), so it renders immediately without waiting for `getAction`. Optional: strips without the `/apps` context omit it, and then the toggle row simply does not render.
- `setAutoCheck`: persists the auto-check preference (an admin-gated server action).

### `AutoCheckRow`

Optimistic on/off switch for n8n's page-load update probe: flips immediately, persists through the server action, and reverts on error (`setOn(!next)` in the `catch`). There is no `router.refresh()`: the action's `revalidatePath("/apps")` already re-renders the page (card note included) in the action response, and a second refresh would run the Docker Hub probe and the git fetches twice. The state is prop-synced so an external refresh (another tab, a failed persist) wins.

### `N8nSettings`

Settings button and modal for the n8n quick-install card. It reads the running container's current public-URL env (`N8N_HOST`, `N8N_PROTOCOL`, `WEBHOOK_URL`) and any `/domains` routing slots pointing at port `5678`, then lets the operator pick or paste a public URL. Apply recreates the container with the new env; workflows in `n8n_data` are preserved. It also hosts the per-app "auto-check for updates" switch (a panel-side preference, rendered above the container settings so it works even when the container env cannot be read).

UX detail: editing the Public URL field auto-derives Host and Protocol, so the operator only has to fill in one place. The derived values stay visible (read-only) underneath as a sanity check.

- Load effect: loads once per open (deps `[open]` only, with an `eslint-disable-next-line react-hooks/exhaustive-deps`). The `getAction` prop gets a new identity whenever the page refreshes (another action, a finished task, the n8n auto-check toggle), and depending on it reloaded the settings and wiped what the operator had typed.
- Initial public URL: prefers the explicit `WEBHOOK_URL`, because that is what n8n actually hands to webhook URLs; falls back to deriving it from host plus protocol.
- `derived`: host and protocol derived from the public URL the operator typed or pasted, surfaced so the operator sees exactly what is about to land in the `docker run`. The `URL` constructor handles `https://x.example.com/foo` vs `https://x.example.com` vs `x.example.com` (with a fallback).
- `normalizedUrl` always ends with a trailing slash (`${proto}://${host}${u.pathname || "/"}`, then a slash added when missing). n8n's webhook generator appends the webhook path (`webhook/<id>`) to this URL without a slash of its own, so a missing trailing slash here would end up as `https://hostwebhook/<id>`.

## `src/components/QuickInstallStrip/N8nUpdateButton.tsx`

### `N8nUpdateButton`

The "Update available" affordance for the n8n quick-install card. The agent's `/quick-install` list flags n8n when the registry serves a newer `n8nio/n8n` image than the running container; this pill renders top-right of the card only then. Click, confirm, then pull the latest image and recreate the container (workflows and credentials in the `n8n_data` volume preserved, public-URL env and bind kept), with the docker log streamed live. On success the page refreshes so the badge disappears.

- `openedWith`: `useActionState` keeps the last result. Reopening after a failed update showed that task's log and no Confirm, so no retry until a reload. The dialog now opens past a finished task (and past an error), and a failed task offers Try again. A task still running stays on show, so a second click cannot start a second update.
- `started`: once the task is accepted the dialog is handed over to the streaming log and the component's own Close button, so `ConfirmDialog`'s built-in action row is hidden (`hideActions={started}`).
- `onConfirm` calls `formAction` inside `startTransition`; otherwise `pending` never turns true and a second click starts a second update.

## `src/components/QuickInstallStrip/PhpMyAdminSettings.tsx`

### `PhpMyAdminSettings`

Settings button and modal for the phpMyAdmin quick-install card. It reads the running container's current `PMA_ABSOLUTE_URI` and any `/domains` routing slots pointing at port `8081`, then lets the operator pick or paste a public URL. Applying recreates the container with the new env var so phpMyAdmin's session-cookie-secure detection works behind the nginx HTTPS proxy. The bind is preserved.

The "Failed to set session cookie. Maybe you are using HTTP instead of HTTPS" error on the phpMyAdmin login page is exactly this: the image does not trust `X-Forwarded-Proto` by default, so it thinks the request came in over HTTP and refuses to set the Secure cookie the browser needs. Setting `PMA_ABSOLUTE_URI` to the real HTTPS URL fixes it.

- Load effect: loads once per open (deps `[open]` only, with an `eslint-disable-next-line react-hooks/exhaustive-deps`). The `getAction` prop gets a new identity whenever the page refreshes (another action, a finished task, the n8n auto-check toggle), and depending on it reloaded the settings and wiped what the operator had typed.
- `normalizedUrl`: normalised on submit to always include a scheme and a trailing slash, so the operator can paste `pma.example.com` and `https://pma.example.com/` is persisted. Empty stays empty, which means "clear the var".

## `src/components/QuickInstallStrip/QuickInstallStrip.module.css`

- `.settingsBtn`: the cog button next to the bind/Open/Installed control on cards that have editable per-app settings (Roundcube at the time it was written; n8n and phpMyAdmin use it too). A square 24px icon button that blends with the card surface.
- `.updateBadge`: the "Update available" pill, top-right of a quick-install card (currently n8n). Only rendered when the agent reports the registry has a newer image than the running container. Accent-filled to draw the eye; it overlays the card through absolute positioning (the card is `position: relative; overflow: hidden`).
- `.autoCheckNote`: the tiny "update check on/off" note in a card's body (currently n8n only). It tells the operator at a glance whether the page-load registry probe is enabled; the actual toggle lives in the card's settings popup.
- `.dotWarn`: the Tailscale card's state dot when it needs a hand (not logged in, waiting for approval).
- `.switch`: the switch for the per-app auto-check toggle inside a settings popup. Same look as the `/apps` `AutoUpdateCheckToggle` switch, kept as a local copy because that module is page-scoped and this one is component-scoped.

## `src/components/QuickInstallStrip/QuickInstallStrip.tsx`

The quick-install strip: one card per recipe with Install, bind (LOCAL/PUBLIC), Open/Route, per-app settings and the Tailscale card.

### `Props`

- `heading`: overrides the strip's heading (defaults to "Quick install").
- `hint`: overrides the small hint shown next to the heading.
- `getRoundcubeSettings`: Roundcube-specific; reads the current IMAP/SMTP settings from the running container so the panel UI can show them as editable.
- `updateRoundcubeSettings`: Roundcube-specific; applies edited settings (recreates the container, wipes the cached config volume).
- `getN8nSettings`: n8n-specific; reads the current public-URL env plus routing-slot suggestions.
- `updateN8nSettings`: n8n-specific; applies an edited public URL (recreates the container).
- `updateN8n`: n8n-specific; pulls the latest image and recreates the container. Powers the "Update" pill shown top-right of the n8n card when a newer `n8nio/n8n` image is available. Optional: only the `/apps` strip surfaces n8n, so the `/databases` strip can omit it.
- `n8nAutoCheck`: n8n-specific; whether the page-load Docker Hub probe for a newer `n8nio/n8n` image is enabled. Rendered as a small on/off note on the card and toggled from the settings popup. Deliberately per-app: the apps-wide auto-check toggle only covers panel-managed git apps. Optional: strips that never render n8n (`/databases`) omit both this and `setN8nAutoCheck`.
- `setN8nAutoCheck`: n8n-specific; persists the auto-check preference (an admin-gated server action; revalidates `/apps`).
- `getPhpMyAdminSettings`: phpMyAdmin-specific; reads `PMA_ABSOLUTE_URI` plus the port-8081 routing slots.
- `updatePhpMyAdminSettings`: phpMyAdmin-specific; applies an edited public URL (recreates the container). Fixes the session-cookie-secure mismatch when phpMyAdmin sits behind the nginx HTTPS proxy.
- `showRouteButton`: shows the "Route" link on LOCAL-bound `web_ui` recipes. Default `true`. On `/databases` the operator is actively configuring DB tools and `/domains` routing is part of that flow, so the link is useful. On `/apps` the strip is just a secondary install surface; adding domain routing belongs on the dedicated `/domains` page, not as a call to action buried at the bottom of the apps list. `/apps` passes `false` to declutter.
- `tailscale`: the Tailscale card state (built on the server from the agent status) and whether this session may open its dialog (`canManage`: admins only, because the dialog shows the login link). Only `/apps` passes it.

### `QuickInstallStrip`

- `finishedTasks` / `installBusy` / `bindBusy`: the actions return as soon as the agent accepts a task, so `pending` alone re-enabled Install while apt was still running and a second click started a second install. A task counts as running until its `TaskProgress` reports completion.
- n8n card body: the per-app update-check state (currently n8n only) is shown so the operator can tell at a glance why the Update pill is or is not appearing; it is flipped from the settings cog.
- Tailscale card body: shows this server's tailnet address where other cards show their port, and the connection state.
- The "Route" link (LOCAL bind, `showRouteButton`): a LOCAL bind means the container only listens on 127.0.0.1, so the only way to reach it from the outside is an nginx vhost on this host that proxies a subdomain to `127.0.0.1:<port>`. The link deep-links to `/domains?port=<port>`, which pre-fills the Add domain form with Mode = "Reverse proxy to port" and the upstream port already set; the operator just types the subdomain and submits. It solves the "I bound to LOCAL and now nothing works" confusion the previous UI baked in.
- MariaDB / PostgreSQL rows (`DbBindForm`): systemd-managed DB engines (not docker), with the same LOCAL/PUBLIC dropdown as the web UIs but a harder confirmation flow. A database has no built-in login wall, so flipping to PUBLIC instantly exposes the engine to the internet (UFW is opened server-side); one misclick is a bad day. Hence the confirmation gate and reverting the select if the operator backs out. The gate is `BindForm`'s styled `ConfirmDialog` (danger tone, with the engine-specific checklist as its body), not a native `window.confirm`.

### `BindForm`

A LOCAL/PUBLIC dropdown with a confirmation before going PUBLIC. A controlled `<select>` whose LOCAL to PUBLIC change opens the app's styled `ConfirmDialog` (centred, danger tone) instead of a native `window.confirm`. Submission is dispatched imperatively through the bound server action so the dropdown can stay on its current value until the operator actually confirms, and snap back if they cancel. The select is re-synced to the server's truth whenever the live bind changes AND after any in-flight toggle settles, so a failed toggle can never leave the dropdown showing a state that was not applied (critical for the LOCAL direction: showing "local" while the port is still open would be dangerously misleading).

- Prop `children`: the confirm dialog's body.
- Effect on `currentBind`: syncs to the server's truth when the live bind changes (a successful toggle revalidates `/apps` and `/databases`).
- Settle effect: after any toggle settles (`pending` true to false, tracked in `wasPending`), the server value is re-asserted. This catches the failure path where the action errored and `currentBind` never moved, so an optimistic value would otherwise stick.
- `submit`: `setValue(bind)` is optimistic and reconciled by the two effects. The action runs inside `startTransition`, or `pending` never turns true: the select stayed enabled mid-toggle and the settle effect never ran.
- `onSelect`: a change to `0.0.0.0` from a non-public bind is deferred to the styled confirm. The select is controlled, so not calling `setValue` keeps it visually on the current bind until the operator confirms.

### `DbBindForm`

For the systemd-managed DB engines (MariaDB, PostgreSQL). A database has no built-in login wall, so a misclick to PUBLIC instantly exposes auth attempts from the entire internet.

- `currentBind` null (the engine is stopped or listens nowhere): the select stands on "Not listening: choose where", and choosing an address starts it again.

### `ContainerBindForm`

For docker web UIs (pgAdmin, phpMyAdmin, n8n). Docker publishes container ports in its own firewall rules, ahead of UFW: PUBLIC means the whole internet, and no UFW rule can narrow it. The tooltip used to say "UFW must allow it".

## `src/components/QuickInstallStrip/RoundcubeSettings.tsx`

### `RoundcubeSettings`

Settings button and modal for the Roundcube quick-install card. The dialog reads the running container's current IMAP/SMTP target, shows the operator both the current value AND postfix's `myhostname` (so drift is visible at a glance), and lets them edit and apply new values. Apply spawns an agent task that stops and recreates the container and wipes the cached config volume.

- `mailHost`, `imapPort` (default `993`), `smtpPort` (default `587`): form-controlled fields prefilled from the loaded settings.
- Load effect: fetches the current settings every time the dialog opens, so the operator always sees fresh values, not whatever was cached from the last visit. It loads once per open (deps `[open]` only, with an `eslint-disable-next-line react-hooks/exhaustive-deps`): the `getAction` prop gets a new identity whenever the page refreshes (another action, a finished task, the n8n auto-check toggle), and depending on it reloaded the settings and wiped what the operator had typed.
- `onTaskComplete`: when the apply task finishes successfully it refreshes the parent route (`router.refresh()`) so the strip re-renders with up-to-date container state. The dialog stays open so the operator can see the "ok" log; closing is manual.

## `src/components/QuickInstallStrip/TailscaleManager.module.css`

- `.cardBtn`: the Tailscale card's button fills the action row (`flex: 1`) like Install does.

## `src/components/QuickInstallStrip/TailscaleManager.tsx`

### `TailscaleManager`

The Tailscale card's button: "Log in" until this server is on a tailnet (`needs_login`, `waiting_login`), "Manage" after. It opens the Tailscale dialog. `className` replaces the card's button style (the setup wizard's Apps step uses its own).

- `TailscaleDialog` is mounted only while open, so every open reads the state fresh.

### `TailscaleDialog`

Everything about Tailscale on this server: state and addresses, log in (a link someone opens, or an auth key), settings, connect / disconnect / log out, the other machines, and a box for any other tailscale command.

- `loginTask`: the login task to follow, either started here or found running on open.
- `moving` and its effect: polls `refresh` every `3000` ms (only while the tab is visible) while something happens without a click here: a login waiting for its link, tailscaled starting, an admin approving the machine (phases `waiting_login`, `starting`, `needs_approval`).
- `loggedIn`: "Starting" with `backend_state === "Starting"` is a logged-in server connecting and counts as logged in; `NoState` (also shown as starting) is tailscaled not knowing yet, so it gets no controls.
- `<SettingsForm key={JSON.stringify(status.prefs)}>`: keyed on the saved settings, so after a save the form starts from them.

### `LoginForm`

- `opts`: a login sets everything (`tailscale up --reset`), so the form starts from the server-friendly defaults (for example `ssh: false`, the current hostname) rather than whatever tailscaled holds.

### `CommandBox`

A one-line box for any other tailscale command (advertise routes, serve, ping a machine, and so on; `EXAMPLES` lists `status`, `netcheck`, `ip -4`, `serve status`, `version`). It goes through the Terminal's endpoint (`/api/terminal/exec`: admin only, audited, streamed, Stop kills it), but always as `tailscale` with the typed words as plain arguments: see `lib/tailscale.ts` `tailscaleCommand`.

- Unmount effect: closing the dialog stops a command still running (`abortRef.current?.abort()`).
- The response is NDJSON, one frame per line; a chunk can end mid-frame, so the tail is buffered.

### `Linkified`

Output text with its `https` links clickable, because `tailscale up` and `tailscale serve` print the URL to open.

## `src/components/NavPending/NavPending.tsx`

Shows the page skeleton in the content area while a sidebar link is loading. History: the sidebar row got a spinner (`useLinkStatus`) but the old page stayed on screen until the new one arrived; `(panel)/loading.tsx` does not cover navigation between sibling pages, because the router keeps the old page up until the server answers.

- `NavPendingProvider`: holds a count of links that report pending; `pending` is `count > 0`. A count, not a flag, so a second click while the first is still loading does not clear it early.
- `useReportNavPending(pending)`: called from `SidebarLinkLabel` with its `useLinkStatus().pending`. Adds one while true and takes it back in the effect cleanup, so a link that unmounts mid-load cannot leave the skeleton stuck.
- `NavPendingContent`: renders `SkeletonPage` (`role="status"`) and hides the old page with `display: none` instead of unmounting it, so its state is kept if the navigation is cancelled. `display: contents` otherwise, so the wrapper adds no box to the layout.

## `src/components/ReadFailed/ReadFailed.tsx`

### `ReadFailed`

The line a page shows in the place of a list it could not read: what is missing, that it is not gone, and to reload. An empty list is only shown when the server answered that there is nothing.

## `src/components/RefreshKeepAlive/RefreshKeepAlive.tsx`

### `RefreshKeepAlive`

Renews the session when the operator uses the panel (`ACTIVITY_EVENTS`: `pointerdown`, `keydown`, `wheel`, `touchstart`), so the session setting works as an idle timeout: it ends that long after the last activity. It used to renew every 50 minutes no matter what, so an untouched tab kept the session alive forever, and a timeout under 50 minutes signed the operator out mid-use.

- `minGapMs = Math.max(30_000, ttlSeconds * 250)`: at most one renewal per quarter of the lifetime (and never more than one per 30 s). The first activity after a page load always renews, since the token's age is unknown here.

## `src/components/ServiceIcon/ServiceIcon.tsx`

### `ServiceIcon`

Render priority (default `size` `36`):

1. Try `/public/icons/<slug>.svg`: drop the vendor's official logo there and it is served instead of the inline stylized mark.
2. If that 404s (file absent), fall back to the inline geometric icon defined in this file.

There is no manual registry to keep in sync: adding or removing a file in `/public/icons/` flips the icon automatically.

- The `<img>` (`/icons/<slug>.svg`, `alt=""`, `objectFit: contain`) keeps its `eslint-disable-next-line @next/next/no-img-element` directive: a plain `<img>` is used on purpose, not `next/image`, and its `onError` also sets `staticFailed`.
- Mount effect: a 404 that lands before hydration never reaches `onError` (React attaches it too late), which left a broken-image box, so the image is checked once mounted (`complete && naturalWidth === 0` sets `staticFailed`).

### `TailscaleMark`

Tailscale's nine dots: the T (top row plus middle column; `solid` holds `0,0`, `1,0`, `2,0`, `1,1`, `1,2`) solid, the rest faint.

### `PgVectorMark`

Postgres blue (`#6aa1ff`, matching `PostgresMark`) plus an embedding-vector arrow with scattered points, so it reads as "Postgres vectors" and stays visually distinct from Qdrant's magenta `VectorField`.

## `src/components/Sidebar/NavIcon.tsx`

The sidebar nav glyphs. They are hand-drawn rather than pulled from an icon package: the panel ships no icon dependency and this set is twenty marks, not two thousand.

House rules for anything added here:

- 24x24 `viewBox`, artwork inside 2.5..21.5, whole or half-pixel coordinates.
- Outline geometry only. Stroke, width, caps and joins come from the `NavIcon` component, so the glyphs themselves carry no stroke attributes. The one exception is a solid indicator dot, which sets `fill="currentColor"`.
- `currentColor` throughout, never a literal colour: `Sidebar.module.css` recolours the icon on hover and for the active row, and the whole panel is re-themed from a single operator-chosen accent.
- Silhouettes must stay distinct. These render 16px tall, stacked about 6px apart in one column, so "a rounded rect with something in it" is a shape the set can afford maybe twice.

### `GLYPHS`

- `dashboard`: bento panels, deliberately uneven; an even 2x2 grid reads as "apps".
- `apps`: an isometric crate: a deployed app is a thing you ship.
- `cron`: a clock face on an open arc with an arrowhead: time, but recurring.
- `services`: a cog. The only gear in the set; Settings uses sliders precisely so this one stays unambiguous. The teeth are radial stubs off a ring rather than a toothed outline, because a true toothed profile turns to mush at 16px.
- `drive`: a drive enclosure: a platter seam across the middle, two activity LEDs on the lower band. Resist adding a long slot line under the seam: a rounded rect with one full-width rule and one short one below it reads as a bank card.
- `redirects`: a bent arrow: a request comes in along the top and is sent on somewhere else. It is the only arrow in the set, so it cannot be confused with the globe above it (the `domains` glyph).
- `networks`: two servers with a pulse running between them: they check on each other. The only zigzag in the set; MCP's hub has no line between peers.
- `backups`: an archive crate, kept deliberately flat so it never reads as the database drum (the `databases` glyph) sitting near it in the sidebar. The removed note said "two rows above"; in the current sidebar (`SECTIONS` in `Sidebar.tsx`) and in `GLYPHS`, Databases is directly above Backups, so the two marks are neighbours and the distinction matters even more.
- `serverSnapshots`: a two-unit server with an arrow leaving it: the whole server, moved.
- `logs`: a frameless log stream: timestamp stubs paired with ragged output. A page outline here would collide with Audit, which is a page plus a magnifier.
- `audit`: the record, plus a lens over it. The lens tucks over the page's corner rather than crossing its body, because overlapping outlines go to mush at 16px.
- `firewall`: brick courses with staggered joints. Not a shield: a shield says "we are protected", a wall says "here is the barrier you are editing".
- `settings`: sliders, not a cog; the cog belongs to System services.
- `mcp`: hub and spokes: an agent endpoint with tools hanging off it.

## `src/components/Sidebar/Sidebar.module.css`

`.countBadge`: the red count on My Networks ([panel-transfer.md](panel-transfer.md)).

- `.nav` (the first rule, the sidebar's own box) `padding: 16px 12px 50px`: the `50px` bottom padding is extra room below the last link so it never sits on the bottom edge when the list scrolls.
- `.linkIcon`: icons inherit colour from the row, so hover and active recolour them for free. They sit one step dimmer than the label at rest: the label is what you read, the icon is what you aim at.
- `.statusBadge`: the on/off badge after a label (MCP): a filled circle with a white check or dash. It has its own colours, not the row's, because it must read the same at rest, on hover and on the active row.

## `src/components/Sidebar/Sidebar.tsx`

`incoming` puts a red count (`countBadge`) on My Networks while transfer requests wait for an answer ([panel-transfer.md](panel-transfer.md)).

### `SECTIONS`

- "Storage" group: Drive (`/files/drive`) deep-links into the Files browser's `drive` root. Same machinery, separate entry: "my files" and "the server's guts" are different jobs and should not share a starting point.

### `Sidebar`

- `activeHref`: the longest matching href wins. A plain per-item prefix test would light up BOTH "Drive" (`/files/drive`) and "Files" (`/files`) while browsing the drive, since `/files/drive` is prefixed by `/files`.

### `SidebarLinkLabel`

- Prop `status`: a feature switched on or off, shown as a badge after the label.
- `pending` (`useLinkStatus`): replaces the badge with a spinner, and is passed to `useReportNavPending` so the content area shows the skeleton too.

### `StatusBadge`

A green check (on) or a red dash (off) in a filled circle; its text is "Enabled" or "Disabled".

## `src/components/StatusBadge/StatusBadge.module.css`

- `.info`: the light-blue tone (`#7cc4ff`) for in-flight states (for example task RUNNING). It distinguishes "work in progress" from "finished successfully" (green `ok`).
