import "server-only";
import { agent } from "@/lib/agent";
import type { Tool } from "../types";

export const TOOLS: Tool[] = [
  {
    page: "System services",
    name: "services.list",
    description: "Every systemd service on the server: the loaded ones (`systemctl list-units --type=service --all`) and the installed ones that are disabled and stopped.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.services.list(),
  },
  {
    page: "System services",
    name: "system.services",
    description:
      "Core service health for the first-run wizard: nginx, mariadb, postfix, dovecot, pdns, rspamd, fail2ban, vps-panel-agent, vps-panel. Reports installed/active/enabled per unit + the quick-install slug to repair it.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.system.services(),
  },
];
