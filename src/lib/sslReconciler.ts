import "server-only";
import { revalidatePath } from "next/cache";
import { agent } from "@/lib/agent";
import { db } from "@/lib/db";
import { writeAudit } from "@/lib/audit";

export function pollSslTaskAndReconcile(
  domain: string,
  taskId: string,
  actorId: number | null,
): void {
  const POLL_INTERVAL_MS = 5_000;
  const MAX_TOTAL_MS = 15 * 60 * 1000;

  const started = Date.now();

  const tick = async (): Promise<void> => {
    if (Date.now() - started > MAX_TOTAL_MS) {
      const msg = `ssl task ${taskId} did not finish within 15 minutes`;
      try {
        db()
          .prepare(`UPDATE sites SET last_ssl_error = ? WHERE domain = ?`)
          .run(msg, domain);
        writeAudit({
          actorId,
          action: "sites.ssl_reconcile",
          target: domain,
          result: "error",
          message: msg,
        });
      } catch {
      }
      return;
    }

    let task;
    try {
      task = await agent.tasks.get(taskId);
    } catch {
      setTimeout(tick, POLL_INTERVAL_MS).unref?.();
      return;
    }

    if (task.status === "pending" || task.status === "running") {
      setTimeout(tick, POLL_INTERVAL_MS).unref?.();
      return;
    }

    try {
      if (task.status === "succeeded") {
        db()
          .prepare(
            `UPDATE sites SET ssl_issued_at = datetime('now'), last_ssl_error = NULL WHERE domain = ?`,
          )
          .run(domain);
        writeAudit({
          actorId,
          action: "sites.ssl_reconcile",
          target: domain,
          result: "ok",
          message: `task ${taskId} succeeded`,
        });
      } else {
        const lastLine =
          task.log.length > 0 ? task.log[task.log.length - 1] : "ssl task failed";
        const msg = lastLine.length > 500 ? lastLine.slice(0, 500) : lastLine;
        db()
          .prepare(`UPDATE sites SET last_ssl_error = ? WHERE domain = ?`)
          .run(msg, domain);
        writeAudit({
          actorId,
          action: "sites.ssl_reconcile",
          target: domain,
          result: "error",
          message: `task ${taskId}: ${msg}`,
        });
      }
      revalidatePath("/domains");
      revalidatePath(`/domains/${encodeURIComponent(domain)}`);
    } catch {
    }
  };

  setTimeout(tick, POLL_INTERVAL_MS).unref?.();
}
