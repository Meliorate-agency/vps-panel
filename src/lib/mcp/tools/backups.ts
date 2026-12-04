import "server-only";
import { agent } from "@/lib/agent";
import type { Tool } from "../types";

export const TOOLS: Tool[] = [
  {
    page: "Backups",
    name: "backups.list",
    description: "List restic snapshots with id, timestamp, included paths, and hostname.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.backups.list(),
  },
  {
    page: "Backups",
    name: "backups.run",
    description:
      "Trigger the standard full restic backup (the panel's default path set). Returns a task_id; stream the log via tasks.get.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.backups.run(),
  },
];
