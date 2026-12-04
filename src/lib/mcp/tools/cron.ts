import "server-only";
import { agent } from "@/lib/agent";
import { type Tool } from "../types";

export const TOOLS: Tool[] = [
  {
    page: "Cron jobs",
    name: "cron.list",
    description: "List cron jobs the panel manages (written into /etc/cron.d/vps-panel-*).",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.cron.list(),
  },
];
