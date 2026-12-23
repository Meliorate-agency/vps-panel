import "server-only";
import { agent } from "@/lib/agent";
import type { Tool } from "../types";

export const TOOLS: Tool[] = [
  {
    page: "Backups",
    name: "backups.list",
    description: "List restic snapshots with id, timestamp, included paths, and hostname. An empty list means no backup was ever made; a repository that cannot be read is an error, not an empty list.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.backups.list(),
  },
  {
    page: "Backups",
    name: "backups.run",
    description:
      "Trigger the standard full restic backup (the panel's default path set). Returns a task_id; stream the log via tasks.get. When a database dump fails the task fails and no older backup is thinned out.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    call: async () => agent.backups.run(),
  },
];
