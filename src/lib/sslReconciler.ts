import "server-only";
import { revalidatePath } from "next/cache";
import { agent } from "@/lib/agent";
import { db } from "@/lib/db";
import { writeAudit } from "@/lib/audit";

const g = globalThis as { __sslWatched?: Set<string> };
const watched = (g.__sslWatched ??= new Set<string>());

type SslRow = { domain: string; last_ssl_error: string | null };

export async function settleUnwatchedSsl(rows: SslRow[]): Promise<void> {
  const open = rows.filter((r) => r.last_ssl_error === null && !watched.has(r.domain));
  if (open.length === 0) return;
  let tasks;
  try {
    tasks = await agent.tasks.list();
  } catch {
    return;
  }
  for (const row of open) {
    if (watched.has(row.domain)) continue;
    const newest = tasks.find((t) => t.kind === `sites.ssl:${row.domain}`);
    if (newest && (newest.status === "pending" || newest.status === "running")) {
      pollSslTaskAndReconcile(row.domain, newest.id, null);
      continue;
    }
    const status = await agent.sites.status(row.domain).catch(() => null);
    if (!status || status.cert_exists) continue;
    const log =
      newest?.status === "failed"
        ? await agent.tasks.get(newest.id).then((t) => t.log, () => [])
        : [];
    const reason = (log[log.length - 1] ?? "The certificate request did not finish. Try again.").slice(0, 500);
    db()
      .prepare(`UPDATE sites SET last_ssl_error = ? WHERE domain = ? AND last_ssl_error IS NULL`)
      .run(reason, row.domain);
    row.last_ssl_error = reason;
  }
}

export function pollSslTaskAndReconcile(
  domain: string,
  taskId: string,
  actorId: number | null,
): void {
  const POLL_INTERVAL_MS = 5_000;
  const MAX_TOTAL_MS = 15 * 60 * 1000;

  const started = Date.now();
  watched.add(domain);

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
      watched.delete(domain);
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

    watched.delete(domain);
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
