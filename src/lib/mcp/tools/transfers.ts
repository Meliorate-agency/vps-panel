import "server-only";
import { agent } from "@/lib/agent";
import { accept, decline, incomingForMcp } from "@/lib/transfers/flow";
import { setRedirect } from "@/lib/transfers/cutover";
import { listTransfers, parseCutover, toView } from "@/lib/transfers/store";
import { requireString, type Tool } from "../types";

const ID = { type: "string" as const, description: "The transfer id from transfers.list_incoming." };

export const TOOLS: Tool[] = [
  {
    page: "My Networks",
    name: "transfers.inventory",
    description:
      "What this server can transfer to another server in My Networks (My Networks > Transfer to…): apps (with runtime, domain, port and the databases they seem to use), sites, DNS zones, PostgreSQL and MariaDB databases, mail domains with their mailboxes, SSH login keys per user and root's key pairs. Items with a problem cannot be moved. Read-only: the transfer itself is started by a person in the panel, with their password.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.transfers.inventory(),
  },
  {
    page: "My Networks",
    name: "transfers.list",
    description:
      "Transfers this server sent (outgoing) and received (incoming) in the last 7 days, plus every unfinished or failed one: state, the other server, items and the result per item. For a finished outgoing transfer also the switch-over state: which names move, whether DNS was pointed at the new server (and which records changed), mail syncs, and whether the items were removed from this server.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () =>
      listTransfers().map((row) => {
        const v = toView(row);
        return {
          id: v.id,
          direction: v.direction === "out" ? "outgoing" : "incoming",
          state: v.state,
          state_text: v.stateText,
          other_server: { name: v.peerName, url: v.peerUrl },
          network: v.networkName,
          created_at: new Date(v.createdAt).toISOString(),
          error: v.error,
          progress: v.progress ? { stage: v.progress.stage, percent: v.progress.percent, detail: v.progress.line, at: new Date(v.progress.at).toISOString() } : null,
          redirect_until_ns_change: v.direction === "out" ? parseCutover(row).autoDns : undefined,
          items: v.items.map((i) => ({ kind: i.kind, name: i.name, bytes: i.bytes })),
          installed: v.results.map((r) => r.key),
          not_installed: v.skipped,
          switch_over: v.cutover
            ? {
                names: v.cutover.names,
                new_addresses: { ipv4: v.cutover.ipv4, ipv6: v.cutover.ipv6 },
                dns_changes: v.cutover.dns,
                zones_moved: v.cutover.zonesMoved,
                redirect: {
                  on: v.cutover.autoDns,
                  applied_at: v.cutover.autoDnsAt ? new Date(v.cutover.autoDnsAt).toISOString() : null,
                  error: v.cutover.autoDnsError,
                  name_servers_changed: v.cutover.nsMoved,
                  waiting_for_registrar: v.cutover.zonesMoved.filter((z) => !v.cutover!.nsMoved.includes(z.toLowerCase())),
                },
                name_servers_to_set: v.cutover.zonesMoved.length ? v.cutover.ns : [],
                mail_syncs: v.cutover.syncs.map((s) => ({ state: s.state, at: new Date(s.createdAt).toISOString(), result: s.result, error: s.error })),
                removal: v.cutover.removeState,
              }
            : null,
        };
      }),
  },
  {
    page: "My Networks",
    name: "transfers.list_incoming",
    description:
      "List transfer requests that other servers in My Networks sent to this server and that are not finished: who sent them, every item they would install (apps with env and systemd unit, sites, DNS zones, PostgreSQL and MariaDB databases, mail domains with their mailboxes, SSH login keys, key pairs) with sizes, and this server's own check of each item (ok / note / blocked with the reason). Requests in state pending wait for transfers.accept or transfers.decline and expire after 24 hours.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => incomingForMcp(),
  },
  {
    page: "My Networks",
    name: "transfers.accept",
    description:
      "Accept a pending incoming transfer request. This server checks every item again first and refuses when something is blocked. Then the sending server packs the items and this server downloads and installs them in the background (follow with transfers.list_incoming). Nothing on this server is overwritten: name clashes are refused, app ports are moved to free ones. App services are written by this server, with only the start command taken from the sender. Accepting still trusts the sending server fully: its app code, site settings, databases and SSH login keys are installed here, so accept only when the operator knows and trusts it.",
    inputSchema: { type: "object", properties: { id: ID }, required: ["id"], additionalProperties: false },
    call: async (args) => {
      const id = requireString(args, "id");
      await accept(id, null, "MCP");
      return { ok: true, id, state: "accepted" };
    },
  },
  {
    page: "My Networks",
    name: "transfers.decline",
    description: "Decline a pending incoming transfer request. The sending server is told and nothing is copied.",
    inputSchema: { type: "object", properties: { id: ID }, required: ["id"], additionalProperties: false },
    call: async (args) => {
      const id = requireString(args, "id");
      await decline(id, null, "MCP");
      return { ok: true, id, state: "declined" };
    },
  },
  {
    page: "My Networks",
    name: "transfers.redirect_dns",
    description:
      "Turn on or off the temporary DNS redirect of an outgoing transfer that moves DNS zones. While the registrar still points a moved domain at this server's name servers, this server keeps answering for it: with the redirect on, this server's A/AAAA records in the moved zones (and of moved apps, sites and mail) that point at this server are changed to the new server's address, the same records the new server changed in its copy. For an unfinished transfer it only sets the option and the redirect runs by itself when the transfer is done; for a finished one it runs now. Off sets the changed records back to this server. Once the registrar's name servers point at the new server, transfers.list shows the zone under name_servers_changed and the redirect is no longer used. Same as the tick when sending and Point DNS / Point back here in the panel.",
    inputSchema: {
      type: "object",
      properties: {
        id: { type: "string", description: "The id of an outgoing transfer from transfers.list." },
        on: { type: "boolean", description: "true to redirect to the new server, false to point back here." },
      },
      required: ["id", "on"],
      additionalProperties: false,
    },
    call: async (args) => {
      const id = requireString(args, "id");
      if (typeof args.on !== "boolean") throw new Error("on must be true or false");
      return { ok: true, id, ...(await setRedirect(id, args.on, null, "MCP")) };
    },
  },
];
