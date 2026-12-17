import Table from "@/components/Table/Table";
import StatusBadge from "@/components/StatusBadge/StatusBadge";
import styles from "@/components/page.module.css";
import { config } from "@/lib/config";
import { getSetting } from "@/lib/settings";
import { nodeIdentity, ownUrl } from "@/lib/networks/identity";
import { HEARTBEAT_MS, type McpState, type PeerStats } from "@/lib/networks/protocol";
import { serverLocations, type ServerLocation } from "@/lib/networks/geo";
import { ownMcp, ownStats } from "@/lib/networks/stats";
import { listOpenInvites, networksView, type MemberView, type NetworkView } from "@/lib/networks/store";
import {
  createInviteAction,
  createNetworkAction,
  deleteNetworkAction,
  joinNetworkAction,
  leaveNetworkAction,
  previewInviteAction,
  removeMemberAction,
  revokeInviteAction,
  saveNodeNameAction,
} from "@/server-actions/networks";
import ActionButton, { ActionDialogs } from "./ActionButton";
import AutoRefresh from "./AutoRefresh";
import InviteButton from "./InviteButton";
import NetworkSetup from "./NetworkSetup";
import NodeNameForm from "./NodeNameForm";
import local from "./networks.module.css";
import { requireSession } from "@/lib/auth";
import Link from "next/link";
import { listTransfers, toView } from "@/lib/transfers/store";
import {
  acceptTransferAction,
  declineTransferAction,
  discardTransferAction,
  pointDnsAction,
  pointDnsBackAction,
  removeFromOldAction,
  retryTransferAction,
  syncMailAction,
} from "@/server-actions/transfers";
import { db } from "@/lib/db";
import TransferList from "./TransferList";
import tl from "./transfers.module.css";

export const dynamic = "force-dynamic";

const STATUS = {
  online: { text: "online", tone: "ok" },
  late: { text: "late", tone: "warn" },
  offline: { text: "offline", tone: "danger" },
  waiting: { text: "checking…", tone: "muted" },
  self: { text: "this server", tone: "info" },
} as const;

const MCP = {
  full: { text: "on (full)", tone: "ok", hint: "The MCP endpoint is on with a full-access token." },
  read: { text: "on (read)", tone: "info", hint: "The MCP endpoint is on with a read-only token." },
  off: { text: "off", tone: "muted", hint: "No MCP token is set, so the MCP endpoint is off." },
} as const;

function mcpBadge(state: McpState | undefined, known: boolean) {
  if (!state) {
    return known ? (
      <span className={local.nowrap} title="This server runs an older panel that does not report MCP.">
        unknown
      </span>
    ) : (
      "-"
    );
  }
  const b = MCP[state];
  return (
    <span title={b.hint}>
      <StatusBadge text={b.text} tone={b.tone} />
    </span>
  );
}

function ago(ms: number | null, now: number): string {
  if (!ms) return "never";
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 60) return `${s} s ago`;
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return `${Math.floor(s / 86400)} d ago`;
}

function uptime(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return `${d} d ${h} h`;
  if (h > 0) return `${h} h ${m} min`;
  return `${m} min`;
}

function memberRow(
  net: NetworkView,
  m: MemberView,
  now: number,
  mine: PeerStats | null,
  myMcp: McpState,
  loc: ServerLocation | null,
) {
  const stats = m.self ? mine : m.stats;
  const mcp = m.self ? myMcp : stats?.mcp;
  const status = STATUS[m.status];
  const rtt = m.self ? "" : m.rttMs !== null && !m.error && m.status !== "offline" ? `${m.rttMs} ms` : "-";
  return {
    status: <StatusBadge text={status.text} tone={status.tone} />,
    server: (
      <div className={local.server} title={`Key ${m.fingerprint}`}>
        <span>
          <strong>{m.name}</strong>
          {m.owner && <span className={local.tag}>owner</span>}
        </span>
        <span className={local.addr}>{m.url}</span>
        {m.error && (
          <span className={m.hearing ? local.hint : local.problem}>
            {m.hearing ? `Its pings arrive, but this server cannot reach it: ${m.error}` : m.error}
          </span>
        )}
        {m.oneWay && (
          <span className={local.hint}>
            Its pings stopped reaching this server (Panel access on this server, or a firewall between them?)
          </span>
        )}
      </div>
    ),
    latency: (
      <div className={local.latency}>
        {rtt && <span className={local.nowrap}>{rtt}</span>}
        {loc && (
          <span className={local.place} title={loc.detail}>
            {loc.label}
          </span>
        )}
      </div>
    ),
    seen: m.self ? "" : <span className={local.nowrap}>{ago(m.lastSeen, now)}</span>,
    mcp: mcpBadge(mcp, stats !== null),
    load: <span className={local.nowrap}>{stats ? `${stats.load1.toFixed(2)} / ${stats.cpus}` : "-"}</span>,
    mem: stats ? `${stats.mem}%` : "-",
    disk: stats ? `${stats.disk}%` : "-",
    uptime: <span className={local.nowrap}>{stats ? uptime(stats.uptime) : "-"}</span>,
    actions: m.self ? null : (
      <div className={local.rowActions}>
        <Link
          className={`${styles.btnGhost} ${tl.transferLink}`}
          href={`/networks/transfer?network=${encodeURIComponent(net.id)}&to=${encodeURIComponent(m.key)}`}
          title={`Copy apps, sites, domains, mail, databases or SSH keys from this server to ${m.name}`}
        >
          Transfer to…
        </Link>
        {net.owned && (
          <ActionButton
            label="Remove"
            title={`Remove ${m.name}?`}
            body={`${m.name} leaves "${net.name}" and stops pinging the other servers. It needs a new join code to come back.`}
            confirmLabel="Remove server"
            action={removeMemberAction.bind(null, net.id, m.key)}
          />
        )}
      </div>
    ),
  };
}

function NetworkCard({
  net,
  now,
  mine,
  myMcp,
  ownAddress,
  locations,
}: {
  net: NetworkView;
  now: number;
  mine: PeerStats | null;
  myMcp: McpState;
  ownAddress: string | null;
  locations: Map<string, ServerLocation | null>;
}) {
  const others = net.members.filter((m) => !m.self);
  const online = others.filter((m) => m.status === "online").length;
  const checking = others.filter((m) => m.status === "waiting").length;
  const plural = others.length === 1 ? "" : "s";
  const self = net.members.find((m) => m.self);
  const invites = net.owned ? listOpenInvites(net.id) : [];
  return (
    <div className={styles.section}>
      <div className={local.netHead}>
        <div>
          <h2 className={styles.sectionTitle}>{net.name}</h2>
          <div className={local.sub}>
            {others.length === 0
              ? "No other servers yet."
              : checking === others.length
                ? `Checking ${others.length} other server${plural}…`
                : `${online} of ${others.length} other server${plural} online${checking ? `, ${checking} still being checked` : ""}.`}{" "}
            {net.owned
              ? "This server owns the network: it invites and removes servers."
              : `Owned by ${net.ownerName}, which invites and removes servers.`}
          </div>
        </div>
        <div className={styles.actions}>
          {net.owned && <InviteButton action={createInviteAction.bind(null, net.id)} />}
          {net.owned ? (
            <ActionButton
              label="Delete network"
              title={`Delete "${net.name}"?`}
              body="Every server in it drops the network and stops pinging the others. Its open join codes stop working."
              confirmLabel="Delete network"
              action={deleteNetworkAction.bind(null, net.id)}
            />
          ) : (
            <ActionButton
              label="Leave network"
              title={`Leave "${net.name}"?`}
              body={`This server stops pinging the others, and ${net.ownerName} takes it off the member list. Coming back needs a new join code from ${net.ownerName}.`}
              confirmLabel="Leave network"
              action={leaveNetworkAction.bind(null, net.id)}
            />
          )}
        </div>
      </div>
      {self && ownAddress && self.url !== ownAddress && (
        <div className={local.warnBox}>
          The others know this server as {self.url}, but its address is now {ownAddress}. It moves over by itself
          within a minute once {ownAddress} answers.
        </div>
      )}
      <Table
        scrollX="always"
        columns={[
          { key: "status", label: "Status", width: "110px" },
          { key: "server", label: "Server", width: "260px" },
          { key: "latency", label: "Latency", width: "150px" },
          { key: "seen", label: "Last seen", width: "110px" },
          { key: "mcp", label: "MCP", width: "110px" },
          { key: "load", label: "Load / CPUs", width: "120px" },
          { key: "mem", label: "Memory", width: "90px" },
          { key: "disk", label: "Disk", width: "80px" },
          { key: "uptime", label: "Uptime", width: "100px" },
          { key: "actions", label: "", width: "210px" },
        ]}
        rows={net.members.map((m) => memberRow(net, m, now, mine, myMcp, locations.get(m.url) ?? null))}
        rowKey={(_, i) => net.members[i].key}
      />
      {invites.length > 0 && (
        <div className={local.invites}>
          {invites.map((inv) => (
            <div key={inv.id}>
              Unused join code, valid {Math.max(1, Math.round((inv.expires_at - now) / 60_000))} more min.{" "}
              <form action={revokeInviteAction.bind(null, net.id, inv.id)}>
                <button type="submit" className={styles.btnGhost}>
                  Revoke
                </button>
              </form>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

export default async function NetworksPage() {
  const session = await requireSession();
  const totpRequired = !!(db().prepare(`SELECT totp_enabled FROM users WHERE id = ?`).get(session.userId) as { totp_enabled: number } | undefined)?.totp_enabled;
  const id = nodeIdentity();
  const own = ownUrl();
  const now = Date.now();
  const networks = networksView(now);
  const mine = networks.length > 0 ? await ownStats() : null;
  const myMcp = ownMcp();
  const locations = serverLocations(networks.flatMap((n) => n.members.map((m) => m.url)));
  const transfers = listTransfers().map(toView);
  const incoming = transfers.filter((t) => t.direction === "in");
  const outgoing = transfers.filter((t) => t.direction === "out");

  return (
    <ActionDialogs>
      <AutoRefresh everyMs={HEARTBEAT_MS} />
      <div className={styles.head}>
        <div>
          <h1 className={styles.title}>My Networks</h1>
          <div className={styles.subtitle}>
            Servers in a network ping each other every 10 seconds over HTTPS, so each one shows the others&apos;
            status, latency and load. Every message is signed with the sending server&apos;s own key. A server joins
            with a one-time code from the network&apos;s owner, and only the owner adds or removes servers. A server
            that stops answering for a minute is reported to your Notifications channels.
          </div>
        </div>
      </div>

      {!own.url && <div className={styles.error}>{own.problem}</div>}

      <TransferList
        title="Incoming transfers"
        intro="Another server in your networks asks to copy items here. Nothing is installed until you accept. Each item is checked against this server first; a blocked item is left out and the rest still go ahead."
        transfers={incoming}
        now={now}
        accept={acceptTransferAction}
        decline={declineTransferAction}
        retry={retryTransferAction}
        discard={discardTransferAction}
      />
      <TransferList
        title="Outgoing transfers"
        intro="Copies from this server to another one. Everything keeps running here until you remove it, after the switch-over steps on a finished transfer."
        transfers={outgoing}
        now={now}
        cutover={{
          totpRequired,
          pointDns: pointDnsAction,
          pointDnsBack: pointDnsBackAction,
          syncMail: syncMailAction,
          remove: removeFromOldAction,
        }}
      />

      <div className={styles.section}>
        <h2 className={styles.sectionTitle}>This server</h2>
        <div className={local.serverCard}>
          <dl className={local.facts}>
            <dt>Address</dt>
            <dd>{own.url ? <span className={styles.code}>{own.url}</span> : <span className={styles.muted}>none yet</span>}</dd>
            <dt>MCP</dt>
            <dd>{mcpBadge(myMcp, true)}</dd>
            <dt>Key fingerprint</dt>
            <dd>
              <span className={styles.code}>{id.fingerprint}</span>
            </dd>
          </dl>
          <NodeNameForm
            current={getSetting("networks.node_name", "")}
            fallback={config.panelHost || "the host name"}
            save={saveNodeNameAction}
          />
        </div>
      </div>

      <NetworkSetup
        createAction={createNetworkAction}
        previewAction={previewInviteAction}
        joinAction={joinNetworkAction}
        disabled={!own.url}
      />

      {networks.length === 0 ? (
        <div className={styles.empty}>
          This server is not in a network yet. Create one, or join one with a code from another server.
        </div>
      ) : (
        networks.map((net) => (
          <NetworkCard key={net.id} net={net} now={now} mine={mine} myMcp={myMcp} ownAddress={own.url} locations={locations} />
        ))
      )}
    </ActionDialogs>
  );
}
