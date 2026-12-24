import "server-only";
import { agent, type CreateApp, type TaskState } from "./agent";
import { db } from "./db";

const NEW_SETTINGS_KEPT = "The app is stopped and its settings are kept";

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
    .prepare(`SELECT source_dir, port, subdomain, runtime, ssl_enabled, entrypoint, repo_url FROM apps WHERE name = ?`)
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
    prev.runtime !== req.runtime ||
    prev.entrypoint !== (req.exec_start ?? prev.entrypoint) ||
    prev.repo_url !== (req.repo_url ?? prev.repo_url)
  ) {
    void restoreIfDeployFails(req, prev, taskId);
  }
}

type RecordedSlot = {
  source_dir: string;
  port: number;
  subdomain: string;
  runtime: string;
  ssl_enabled: number;
  entrypoint: string | null;
  repo_url: string | null;
};

async function restoreIfDeployFails(req: CreateApp, prev: RecordedSlot, taskId: string): Promise<void> {
  const task = await finishedTask(taskId);
  if (task?.status !== "failed") return;
  const kept = !!task.log.at(-1)?.includes(NEW_SETTINGS_KEPT);
  db()
    .prepare(
      `UPDATE apps SET source_dir = ?, port = ?, subdomain = ?, runtime = ?, ssl_enabled = ?,
              entrypoint = ?, repo_url = ?
        WHERE name = ? AND source_dir = ? AND port = ? AND subdomain = ? AND runtime = ?
          AND entrypoint IS ? AND repo_url IS ?`,
    )
    .run(
      kept ? req.source_dir : prev.source_dir,
      kept ? req.port : prev.port,
      prev.subdomain,
      kept ? req.runtime : prev.runtime,
      prev.ssl_enabled,
      kept ? (req.exec_start ?? prev.entrypoint) : prev.entrypoint,
      kept ? (req.repo_url ?? prev.repo_url) : prev.repo_url,
      req.name,
      req.source_dir,
      req.port,
      req.subdomain,
      req.runtime,
      req.exec_start ?? prev.entrypoint,
      req.repo_url ?? prev.repo_url,
    );
}

async function finishedTask(taskId: string): Promise<TaskState | null> {
  const deadline = Date.now() + 60 * 60 * 1000;
  while (Date.now() < deadline) {
    await new Promise((r) => setTimeout(r, 3000));
    const task = await agent.tasks.get(taskId).catch(() => null);
    if (task?.status === "succeeded" || task?.status === "failed") return task;
  }
  return null;
}

async function forgetIfDeployFails(name: string, taskId: string): Promise<void> {
  const outcome = (await finishedTask(taskId))?.status;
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
