import "server-only";
import { accept, decline, incomingForMcp } from "@/lib/transfers/flow";
import { requireString, type Tool } from "../types";

const ID = { type: "string" as const, description: "The transfer id from transfers.list_incoming." };

export const TOOLS: Tool[] = [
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
      "Accept a pending incoming transfer request. This server checks every item again first and refuses when something is blocked. Then the sending server packs the items and this server downloads and installs them in the background (follow with transfers.list_incoming). Nothing on this server is overwritten: name clashes are refused, app ports are moved to free ones.",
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
];
