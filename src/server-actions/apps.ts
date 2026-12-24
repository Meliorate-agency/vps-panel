"use server";

import { revalidatePath } from "next/cache";
import { redirect } from "next/navigation";
import {
  agent,
  type AppUpdateQueue,
  type CreateApp,
  type AppEnvFilesResp,
  type DockerImageInfo,
  type DockerImageStatus,
  type DockerSpec,
  type GitStatusResp,
} from "@/lib/agent";
import { requireAdmin, requireSession } from "@/lib/auth";
import { listMcpCommands } from "@/lib/mcpCommands";
import { writeAudit } from "@/lib/audit";
import { db } from "@/lib/db";
import { getSetting, setSetting } from "@/lib/settings";
import { applyAppRouting } from "@/lib/appRouting";
import { recordAppDeploy, slotConflict } from "@/lib/appRows";
import { isAppName } from "@/app/(panel)/apps/appName";
import { envText, readEnvText, sameEnvText } from "@/app/(panel)/apps/envText";
import { withoutLogin } from "@/app/(panel)/apps/repoUrl";

export type ActionResult<T = undefined> =
  | { ok: true; data?: T }
  | { ok: false; error: string };

export type RoutingOutcome = {
  state: "assigned" | "unassigned";
  domain: string;
  port: number;
  bound: boolean;
  log: string[];
};

const AUTO_CHECK_KEY = "apps.auto_check_updates";

export async function getAutoCheckUpdates(): Promise<boolean> {
  await requireSession();
  return getSetting(AUTO_CHECK_KEY, "true") !== "false";
}

export async function setAutoCheckUpdatesAction(
  enabled: boolean,
): Promise<void> {
  const s = await requireAdmin();
  setSetting(AUTO_CHECK_KEY, enabled ? "true" : "false");
  writeAudit({
    actorId: s.userId,
    action: "apps.auto_check_updates",
    target: "/apps",
    result: "ok",
    message: enabled ? "enabled" : "disabled",
  });
  revalidatePath("/apps");
}

export async function refreshGitStatusAction(
  name: string,
): Promise<{ ok: true; status: GitStatusResp } | { ok: false; error: string }> {
  await requireAdmin();
  try {
    return { ok: true, status: await agent.apps.gitStatus(name) };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function deployAppAction(
  _prev: ActionResult<{ taskId: string }> | null,
  fd: FormData,
): Promise<ActionResult<{ taskId: string }>> {
  if (fd.get("runtime") === "docker") return deployDockerApp(fd);
  const s = await requireAdmin();
  const env = envFromForm(fd);
  if (!env.ok) return env;
  const repoUrlRaw = String(fd.get("repo_url") ?? "").trim();
  const stepRaw = String(fd.get("step") ?? "all");
  const step: CreateApp["step"] = (
    ["pull", "install", "build", "deploy", "all"] as const
  ).includes(stepRaw as never)
    ? (stepRaw as CreateApp["step"])
    : "all";
  const req: CreateApp = {
    name: String(fd.get("name") ?? "").trim(),
    source_dir: String(fd.get("source_dir") ?? "").trim(),
    port: Number(fd.get("port") ?? 0),
    subdomain: String(fd.get("subdomain") ?? "").trim().toLowerCase(),
    runtime: String(fd.get("runtime") ?? "node"),
    exec_start: String(fd.get("exec_start") ?? "").trim() || undefined,
    env: env.env,
    issue_ssl: fd.get("issue_ssl") === "on",
    skip_dns_check: fd.get("skip_dns_check") === "on",
    repo_url: repoUrlRaw || undefined,
    step,
  };
  const persistsRow = step === "deploy" || step === "all";
  const auditAction = `apps.${step}`;
  if (persistsRow) {
    const conflict = slotConflict(req.name, req.port, req.subdomain);
    if (conflict) return { ok: false, error: conflict };
  }
  try {
    const accepted = await agent.apps.create(req);
    if (persistsRow) recordAppDeploy(req, accepted.task_id);
    writeAudit({
      actorId: s.userId,
      action: auditAction,
      target: req.name,
      request: req,
      result: "ok",
    });
    return { ok: true, data: { taskId: accepted.task_id } };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: auditAction, target: req.name, request: req, result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

async function deployDockerApp(fd: FormData): Promise<ActionResult<{ taskId: string }>> {
  const s = await requireAdmin();
  const fromGit = fd.get("source") === "git";
  const steps = fromGit ? (["pull", "build", "deploy", "all"] as const) : (["pull", "deploy", "all"] as const);
  const stepRaw = String(fd.get("step") ?? "deploy");
  const step: CreateApp["step"] = (steps as readonly string[]).includes(stepRaw)
    ? (stepRaw as CreateApp["step"])
    : "deploy";
  const name = String(fd.get("name") ?? "").trim();
  const repoUrl = String(fd.get("repo_url") ?? "").trim();
  const env = envFromForm(fd);
  if (!env.ok) return env;
  const buildArgs = readEnvText(fromGit ? String(fd.get("build_args") ?? "") : "", "Build variables");
  if (!buildArgs.ok) return buildArgs;
  const docker: DockerSpec = {
    image: fromGit ? "" : String(fd.get("image") ?? "").trim(),
    container_port: Number(fd.get("container_port") ?? 0),
    volumes: String(fd.get("volumes") ?? "")
      .split(/\r?\n/)
      .map((v) => v.trim())
      .filter(Boolean),
    memory_mb: Number(String(fd.get("memory_mb") ?? "").trim() || 1024),
    cpus: Number(String(fd.get("cpus") ?? "").trim() || 1),
    build: fromGit
      ? {
          context: String(fd.get("context") ?? "").trim() || ".",
          dockerfile: String(fd.get("dockerfile") ?? "").trim() || "Dockerfile",
          args: buildArgs.env,
        }
      : null,
  };
  const req: CreateApp = {
    name,
    source_dir: fromGit ? `/srv/apps/${name}` : "",
    repo_url: fromGit && repoUrl ? repoUrl : undefined,
    port: Number(fd.get("port") ?? 0),
    subdomain: String(fd.get("subdomain") ?? "").trim().toLowerCase(),
    runtime: "docker",
    env: env.env,
    issue_ssl: false,
    skip_dns_check: true,
    step,
    docker,
  };
  if (!fromGit && !docker.image) return { ok: false, error: "Enter an image, e.g. louislam/uptime-kuma:1" };
  if (fromGit && !repoUrl && (step === "pull" || step === "all")) {
    return { ok: false, error: "Enter the repository URL" };
  }
  if ((step === "deploy" || step === "all") && !(docker.container_port >= 1 && docker.container_port <= 65535)) {
    return { ok: false, error: "Enter the port the app listens on inside the container" };
  }
  const persistsRow = step === "deploy" || step === "all";
  if (persistsRow) {
    const conflict = slotConflict(req.name, req.port, req.subdomain);
    if (conflict) return { ok: false, error: conflict };
    const changed = await envChangedMeanwhile(req, fd.getAll("env_before").map(String));
    if (changed) return { ok: false, error: changed };
  }
  try {
    const accepted = await agent.apps.create(req);
    if (persistsRow) recordAppDeploy(req, accepted.task_id);
    writeAudit({ actorId: s.userId, action: `apps.${step}`, target: req.name, request: req, result: "ok" });
    if (persistsRow) revalidatePath(`/apps/${encodeURIComponent(req.name)}`);
    return { ok: true, data: { taskId: accepted.task_id } };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: `apps.${step}`, target: req.name, request: req, result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

export async function dockerImageInfoAction(image: string): Promise<ActionResult<DockerImageInfo>> {
  await requireAdmin();
  try {
    return { ok: true, data: await agent.docker.imageInfo({ image: image.trim() }) };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function dockerBuildInfoAction(name: string): Promise<ActionResult<DockerImageInfo>> {
  await requireAdmin();
  try {
    return { ok: true, data: await agent.docker.imageInfo({ app: name }) };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function refreshImageStatusAction(name: string): Promise<ActionResult<DockerImageStatus>> {
  await requireAdmin();
  try {
    return { ok: true, data: await agent.apps.imageStatus(name) };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function deleteAppAction(
  name: string,
  opts?: { wipe?: boolean },
): Promise<ActionResult> {
  const s = await requireAdmin();
  const wipe = !!opts?.wipe;
  let folderKept: string | null;
  try {
    const deleted = await agent.apps.delete(name, { wipe });
    folderKept = deleted.folder_kept ?? null;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "apps.delete", target: name, result: "error", message: msg });
    return { ok: false, error: msg };
  }
  db().prepare(`DELETE FROM apps WHERE name = ?`).run(name);
  db().prepare(`DELETE FROM app_comments WHERE name = ?`).run(name);
  writeAudit({
    actorId: s.userId,
    action: "apps.delete",
    target: name,
    result: "ok",
    message: !wipe
      ? "kept the folder and data"
      : folderKept === null
        ? "removed the folder and data"
        : `the folder could not be removed: ${folderKept}`,
  });
  revalidatePath("/apps");
  redirect(folderKept === null ? "/apps" : `/apps?folder_left=${encodeURIComponent(name)}`);
}

export async function getAppRepoUrl(name: string): Promise<string | null> {
  await requireSession();
  const row = db()
    .prepare(`SELECT repo_url FROM apps WHERE name = ?`)
    .get(name) as { repo_url: string | null } | undefined;
  return row?.repo_url ?? null;
}

function repoUrlProblem(url: string): string | null {
  const safe =
    new TextEncoder().encode(url).length <= 1024 &&
    !/[ ;|&$`\n]/.test(url) &&
    (url.startsWith("https://") ||
      url.startsWith("http://") ||
      (url.includes("@") && url.includes(":") && !url.startsWith("/")));
  if (!safe) {
    return "Enter a repository URL that starts with https://, or one of the form git@host:owner/repo.git, without spaces.";
  }
  if (!url.includes("://")) {
    const at = url.indexOf("@");
    const afterAt = url.slice(at + 1);
    const colon = afterAt.indexOf(":");
    const host = colon === -1 ? "" : afterAt.slice(0, colon);
    const user = url.slice(0, at);
    if (
      at !== -1 &&
      ["github.com", "gitlab.com", "bitbucket.org"].includes(host.toLowerCase()) &&
      user !== "git"
    ) {
      return `${host} only accepts the SSH user "git", not "${user}". If "${user}" is a Host alias from /root/.ssh/config, write git@${user}:${afterAt.slice(colon + 1)}.`;
    }
  }
  return null;
}

export async function updateAppRepoUrlAction(
  name: string,
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const url = String(fd.get("repo_url") ?? "").trim();
  if (url.length > 0) {
    const problem = repoUrlProblem(url);
    if (problem) return { ok: false, error: problem };
  }
  const value = url.length > 0 ? url : null;
  db()
    .prepare(`UPDATE apps SET repo_url = ? WHERE name = ?`)
    .run(value, name);
  writeAudit({
    actorId: s.userId,
    action: "apps.repo_url.update",
    target: name,
    result: "ok",
    message: value === null ? "(cleared)" : withoutLogin(value),
  });
  revalidatePath(`/apps/${encodeURIComponent(name)}`);
  revalidatePath("/apps");
  return { ok: true };
}

export async function getAppBeforeRestart(name: string): Promise<string> {
  await requireSession();
  const row = db()
    .prepare(`SELECT pre_restart_command FROM apps WHERE name = ?`)
    .get(name) as { pre_restart_command: string | null } | undefined;
  return row?.pre_restart_command ?? "";
}

export async function updateAppBeforeRestartAction(
  name: string,
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const command = String(fd.get("command") ?? "");
  if (command && !listMcpCommands().includes(command)) {
    return { ok: false, error: "That command is not approved any more. Reload the page and choose one from the list." };
  }
  const saved = db()
    .prepare(`UPDATE apps SET pre_restart_command = ? WHERE name = ?`)
    .run(command || null, name);
  if (saved.changes === 0) {
    return { ok: false, error: "The panel has no record of this app yet. Deploy it once first." };
  }
  writeAudit({
    actorId: s.userId,
    action: "apps.before_restart.update",
    target: name,
    result: "ok",
    message: command || "(off)",
  });
  revalidatePath(`/apps/${encodeURIComponent(name)}`);
  return { ok: true };
}

export async function getAppEntrypoint(name: string): Promise<string> {
  await requireSession();
  const row = db()
    .prepare(`SELECT entrypoint FROM apps WHERE name = ?`)
    .get(name) as { entrypoint: string | null } | undefined;
  return row?.entrypoint ?? "/usr/bin/npm start";
}

export async function updateAppEntrypointAction(
  name: string,
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const execStart = String(fd.get("exec_start") ?? "").trim();
  if (!execStart) {
    return { ok: false, error: "Exec start must not be empty." };
  }
  try {
    await agent.apps.setEntrypoint(name, execStart);
    db()
      .prepare(`UPDATE apps SET entrypoint = ? WHERE name = ?`)
      .run(execStart, name);
    writeAudit({
      actorId: s.userId,
      action: "apps.entrypoint.update",
      target: name,
      result: "ok",
      message: execStart,
    });
    revalidatePath(`/apps/${encodeURIComponent(name)}`);
    return { ok: true };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "apps.entrypoint.update",
      target: name,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

async function appLifecycleAction(
  name: string,
  verb: "start" | "stop" | "restart",
): Promise<ActionResult> {
  const s = await requireAdmin();
  if (verb !== "stop" && isUnassigned(name)) {
    return {
      ok: false,
      error: "No domain assigned - pick a routing slot in the Domain section first.",
    };
  }
  try {
    await agent.apps[verb](name);
    writeAudit({ actorId: s.userId, action: `apps.${verb}`, target: name, result: "ok" });
    revalidatePath(`/apps/${encodeURIComponent(name)}`);
    return { ok: true };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: `apps.${verb}`, target: name, result: "error", message: msg });
    revalidatePath(`/apps/${encodeURIComponent(name)}`);
    return { ok: false, error: msg };
  }
}

export async function startAppAction(name: string): Promise<ActionResult> {
  return appLifecycleAction(name, "start");
}

export async function stopAppAction(name: string): Promise<ActionResult> {
  return appLifecycleAction(name, "stop");
}

function isUnassigned(name: string): boolean {
  const row = db()
    .prepare(`SELECT port FROM apps WHERE name = ?`)
    .get(name) as { port: number } | undefined;
  return row !== undefined && row.port === 0;
}

export async function setAppDomainAction(
  name: string,
  _prev: ActionResult<RoutingOutcome> | null,
  fd: FormData,
): Promise<ActionResult<RoutingOutcome>> {
  const s = await requireAdmin();
  const raw = String(fd.get("slot") ?? "").trim();
  const domain = raw === "" ? null : raw.split("|")[0].trim().toLowerCase();
  try {
    const outcome = await applyAppRouting(s.userId, name, domain);
    revalidatePath("/apps");
    revalidatePath(`/apps/${encodeURIComponent(name)}`);
    revalidatePath("/domains");
    return { ok: true, data: outcome };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function restartAppAction(name: string): Promise<ActionResult> {
  return appLifecycleAction(name, "restart");
}

export async function updateAppAction(
  name: string,
): Promise<{ ok: true; taskId: string } | { ok: false; error: string }> {
  const s = await requireAdmin();
  try {
    const accepted = await agent.apps.update(name);
    writeAudit({
      actorId: s.userId,
      action: "apps.update",
      target: name,
      result: "ok",
    });
    return { ok: true, taskId: accepted.task_id };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "apps.update",
      target: name,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export async function updateAllAppsAction(): Promise<
  { ok: true; taskId: string; added: string[] } | { ok: false; error: string }
> {
  const s = await requireAdmin();
  try {
    const res = await agent.apps.updateAll();
    writeAudit({
      actorId: s.userId,
      action: "apps.update_all",
      result: "ok",
      message: res.added.length ? `queued: ${res.added.join(", ")}` : "nothing new to queue",
    });
    return { ok: true, taskId: res.task_id, added: res.added };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "apps.update_all", result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

export async function updateSelectedAppsAction(names: string[]): Promise<
  { ok: true; taskId: string; added: string[] } | { ok: false; error: string }
> {
  const s = await requireAdmin();
  const list = Array.isArray(names) ? names.filter((n) => typeof n === "string" && n.length > 0) : [];
  if (list.length === 0) return { ok: false, error: "Select at least one app" };
  try {
    const res = await agent.apps.updateAll(list);
    writeAudit({
      actorId: s.userId,
      action: "apps.update_selected",
      result: "ok",
      message: res.added.length ? `queued in order: ${res.added.join(", ")}` : "already in the queue",
    });
    return { ok: true, taskId: res.task_id, added: res.added };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "apps.update_selected", result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

export async function appUpdateQueueAction(): Promise<
  { ok: true; queue: AppUpdateQueue } | { ok: false; error: string }
> {
  await requireSession();
  try {
    return { ok: true, queue: await agent.apps.updateQueue() };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function stopAppUpdateQueueAction(): Promise<
  { ok: true; queue: AppUpdateQueue } | { ok: false; error: string }
> {
  const s = await requireAdmin();
  try {
    const queue = await agent.apps.stopUpdateQueue();
    writeAudit({ actorId: s.userId, action: "apps.update_all_stop", result: "ok" });
    return { ok: true, queue };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "apps.update_all_stop", result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

export async function dismissUpdateAllResultAction(taskId: string): Promise<void> {
  await requireSession();
  if (!/^[0-9a-f-]{36}$/.test(taskId)) return;
  setSetting("apps.update_all_dismissed", taskId);
}

export async function restartExternalAppAction(name: string): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await agent.services.action(`${name}.service`, "restart");
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "apps.restart_external", target: name, result: "error", message: msg });
    revalidatePath("/apps");
    return { ok: false, error: msg };
  }
  writeAudit({ actorId: s.userId, action: "apps.restart_external", target: name, result: "ok" });
  revalidatePath("/apps");
  return { ok: true };
}

export async function listAppEnvFilesAction(
  name: string,
): Promise<{ ok: true; data: AppEnvFilesResp } | { ok: false; error: string }> {
  await requireAdmin();
  try {
    const data = await agent.apps.listEnvFiles(name);
    return { ok: true, data };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    return { ok: false, error: msg };
  }
}

export async function saveAppEnvFileAction(
  name: string,
  path: string,
  content: string,
  restart: boolean,
): Promise<
  { ok: true; restarted: string | null } | { ok: false; error: string }
> {
  const s = await requireAdmin();
  try {
    const r = await agent.apps.saveEnvFile(name, { path, content, restart });
    writeAudit({
      actorId: s.userId,
      action: "apps.save_env_file",
      target: name,
      request: { path, restart, bytes: content.length },
      result: "ok",
      message: r.restarted ? `restarted ${r.restarted}` : "saved (no restart)",
    });
    revalidatePath(`/apps/${encodeURIComponent(name)}`);
    return { ok: true, restarted: r.restarted };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "apps.save_env_file",
      target: name,
      request: { path, restart },
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export async function deleteAppEnvFileAction(
  name: string,
  path: string,
  restart: boolean,
): Promise<
  { ok: true; restarted: string | null } | { ok: false; error: string }
> {
  const s = await requireAdmin();
  try {
    const r = await agent.apps.deleteEnvFile(name, { path, restart });
    writeAudit({
      actorId: s.userId,
      action: "apps.delete_env_file",
      target: name,
      request: { path, restart },
      result: "ok",
      message: r.restarted ? `deleted; restarted ${r.restarted}` : "deleted",
    });
    revalidatePath(`/apps/${encodeURIComponent(name)}`);
    return { ok: true, restarted: r.restarted };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "apps.delete_env_file",
      target: name,
      request: { path, restart },
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export async function checkAppSourceStateAction(
  name: string,
): Promise<"missing" | "empty" | "populated" | null> {
  await requireAdmin();
  if (!isAppName(name)) return null;
  try {
    const r = await agent.apps.sourceState(name);
    return r.state;
  } catch {
    return null;
  }
}

function envFromForm(
  fd: FormData,
): { ok: true; env: { key: string; value: string }[] | undefined } | { ok: false; error: string } {
  const text = String(fd.get("env") ?? "");
  if (!fd.has("env") || (text.trim() === "" && !fd.has("env_before"))) return { ok: true, env: undefined };
  return readEnvText(text, "Environment variables");
}

async function envChangedMeanwhile(req: CreateApp, seen: string[]): Promise<string | null> {
  if (req.env === undefined || seen.length === 0) return null;
  let saved: string;
  try {
    saved = envText((await agent.apps.getEnv(req.name)).env);
  } catch {
    return "The saved environment variables could not be read, so nothing was saved. Try again in a moment.";
  }
  if (seen.some((text) => sameEnvText(text, saved))) return null;
  return "The environment variables were changed somewhere else after you opened this page, so nothing was saved. Copy what you typed, reload the page and make your change again.";
}
