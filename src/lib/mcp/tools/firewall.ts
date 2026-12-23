import "server-only";
import { agent } from "@/lib/agent";
import { optionalBoolean, optionalString, requireNumber, requireString, type Tool } from "../types";

export const TOOLS: Tool[] = [
  {
    page: "Firewall & bans",
    name: "firewall.status",
    description:
      "UFW + fail2ban status snapshot: ufw_enabled flag, rules list, listening_ports (proto/address/port/process), fail2ban_active, and warnings: one entry per database port (MariaDB, PostgreSQL, Redis, MongoDB, Elasticsearch, Memcached) that a rule allows from anywhere, with reachable=true when something listens there publicly now. Rules limited to an interface such as docker0 or to a source address are not warned about.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.firewall.status(),
  },
  {
    page: "Firewall & bans",
    name: "firewall.jails",
    description: "List fail2ban jails with the IPs they have banned and total failed-login counters.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.firewall.jails(),
  },
  {
    page: "Firewall & bans",
    name: "firewall.failed_by_ip",
    description:
      "Per-IP failed-login counts for a jail, parsed from /var/log/fail2ban.log. Returns up to 100 entries sorted by attempt count desc.",
    inputSchema: {
      type: "object",
      properties: { jail: { type: "string", description: "Jail name (e.g. sshd, dovecot)." } },
      required: ["jail"],
      additionalProperties: false,
    },
    call: async (args) => agent.firewall.failedByIp(requireString(args, "jail")),
  },
  {
    page: "Firewall & bans",
    name: "firewall.allow",
    description:
      "Open a port in UFW to every address (default proto tcp). Reversible via firewall.deny. A database port (3306, 5432, 6379, 9200, 11211, 27017) is refused with a conflict; pass force=true only when the operator has decided to let anyone on the internet reach that database.",
    inputSchema: {
      type: "object",
      properties: {
        port: { type: "integer", description: "Port to allow.", minimum: 1, maximum: 65535 },
        proto: { type: "string", description: "Protocol. Default 'tcp'.", enum: ["tcp", "udp"], default: "tcp" },
        force: {
          type: "boolean",
          description: "Open a database port to everyone although the agent warned.",
          default: false,
        },
      },
      required: ["port"],
      additionalProperties: false,
    },
    call: async (args) =>
      agent.firewall.allow(
        requireNumber(args, "port"),
        optionalString(args, "proto") ?? "tcp",
        optionalBoolean(args, "force") === true,
      ),
  },
  {
    page: "Firewall & bans",
    name: "firewall.deny",
    description:
      "Close a previously-allowed port in UFW. Denying the SSH port, 80 or 443 is refused with a conflict that says what the port is for; pass force=true only when the operator has decided to block it anyway.",
    inputSchema: {
      type: "object",
      properties: {
        port: { type: "integer", description: "Port to deny.", minimum: 1, maximum: 65535 },
        proto: { type: "string", description: "Protocol. Default 'tcp'.", enum: ["tcp", "udp"], default: "tcp" },
        force: {
          type: "boolean",
          description: "Block a port the server needs (SSH, 80, 443) although the agent warned.",
          default: false,
        },
      },
      required: ["port"],
      additionalProperties: false,
    },
    call: async (args) =>
      agent.firewall.deny(
        requireNumber(args, "port"),
        optionalString(args, "proto") ?? "tcp",
        optionalBoolean(args, "force") === true,
      ),
  },
  {
    page: "Firewall & bans",
    name: "firewall.unban",
    description: "Remove a single IP from a fail2ban jail (lets that IP retry SSH/mail login).",
    inputSchema: {
      type: "object",
      properties: {
        jail: { type: "string", description: "Jail name." },
        ip: { type: "string", description: "IPv4 or IPv6 to unban." },
      },
      required: ["jail", "ip"],
      additionalProperties: false,
    },
    call: async (args) =>
      agent.firewall.unban(requireString(args, "jail"), requireString(args, "ip")),
  },
];
