import "server-only";
import { agent, type CreateApp } from "./agent";
import { db } from "./db";

export function recordedApp(name: string): { runtime: string; source_dir: string } | null {
  const row = db().prepare(`SELECT runtime, source_dir FROM apps WHERE name = ?`).get(name) as
    | { runtime: string; source_dir: string }
    | undefined;
  return row ?? null;
}

export function slotConflict(name: string, port: number, subdomain: string): string | null {
  const row = db()
    .prepare(
      `SELECT name, port, subdomain FROM apps
        WHERE name != ?
          AND ((port = ? AND port != 0) OR (subdomain = ? AND subdomain != ''))
        LIMIT 1`,
    )
    .get(name, port, subdomain) as { name: string; port: number; subdomain: string } | undefined;
  if (!row) return null;
  return row.port === port
    ? `port ${port} is already used by app ${row.name}`
    : `${subdomain} is already used by app ${row.name}`;
}

function unprovenApps(): Map<string, string[]> {
  const g = globalThis as { __appsUnproven?: Map<string, string[]> };
  return (g.__appsUnproven ??= new Map());
}

export function recordAppDeploy(req: CreateApp, taskId: string): void {
  const conn = db();
  const prev = conn
    .prepare(`SELECT source_dir, port, subdomain, runtime, ssl_enabled FROM apps WHERE name = ?`)
    .get(req.name) as RecordedSlot | undefined;
  const existed = !!prev;
  const earlier = unprovenApps().get(req.name);
  conn
    .prepare(
      `INSERT INTO apps (name, source_dir, port, subdomain, runtime, entrypoint, ssl_enabled, repo_url)
       VALUES (?, ?, ?, ?, ?, COALESCE(?, '/usr/bin/npm start'), ?, ?)
       ON CONFLICT(name) DO UPDATE SET
         source_dir=excluded.source_dir, port=excluded.port,
         subdomain=excluded.subdomain, runtime=excluded.runtime,
         entrypoint=COALESCE(?, apps.entrypoint), ssl_enabled=excluded.ssl_enabled,
         repo_url=COALESCE(excluded.repo_url, apps.repo_url)`,
    )
    .run(
      req.name,
      req.source_dir,
      req.port,
      req.subdomain,
      req.runtime,
      req.exec_start ?? null,
      req.issue_ssl ? 1 : 0,
      req.repo_url ?? null,
      req.exec_start ?? null,
    );
  if (!existed || earlier) {
    unprovenApps().set(req.name, [...(earlier ?? []), taskId]);
    void forgetIfDeployFails(req.name, taskId);
  } else if (
    prev.port !== req.port ||
    prev.subdomain !== req.subdomain ||
    prev.source_dir !== req.source_dir ||
    prev.runtime !== req.runtime
  ) {
    void restoreIfDeployFails(req, prev, taskId);
  }
}

type RecordedSlot = { source_dir: string; port: number; subdomain: string; runtime: string; ssl_enabled: number };

async function restoreIfDeployFails(req: CreateApp, prev: RecordedSlot, taskId: string): Promise<void> {
  if ((await taskOutcome(taskId)) !== "failed") return;
  db()
    .prepare(
      `UPDATE apps SET source_dir = ?, port = ?, subdomain = ?, runtime = ?, ssl_enabled = ?
        WHERE name = ? AND source_dir = ? AND port = ? AND subdomain = ? AND runtime = ?`,
    )
    .run(
      prev.source_dir,
      prev.port,
      prev.subdomain,
      prev.runtime,
      prev.ssl_enabled,
      req.name,
      req.source_dir,
      req.port,
      req.subdomain,
      req.runtime,
    );
}

async function taskOutcome(taskId: string): Promise<"succeeded" | "failed" | null> {
  const deadline = Date.now() + 60 * 60 * 1000;
  while (Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 3000));
    let status: string;
    try {
      status = (await agent.tasks.get(taskId)).status;
    } catch {
      continue;
    }
    if (status === "succeeded" || status === "failed") return status;
  }
  return null;
}

async function forgetIfDeployFails(name: string, taskId: string): Promise<void> {
  const outcome = await taskOutcome(taskId);
  const unproven = unprovenApps();
  const isNewest = () => {
    const tasks = unproven.get(name);
    return !!tasks && tasks[tasks.length - 1] === taskId;
  };
  if (!unproven.has(name)) return;
  if (outcome !== "failed") {
    unproven.delete(name);
    return;
  }
  if (!isNewest()) return;
  for (const earlier of (unproven.get(name) ?? []).slice(0, -1)) {
    const status = await agent.tasks
      .get(earlier)
      .then((t) => t.status)
      .catch(() => null);
    if (status !== "failed") {
      unproven.delete(name);
      return;
    }
  }
  if (!isNewest()) return;
  db().prepare(`DELETE FROM apps WHERE name = ?`).run(name);
  unproven.delete(name);
}
