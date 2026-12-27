"use server";

import { revalidatePath } from "next/cache";
import { agent, type BackupPassword, type BackupPlace, type BackupScheduleChange } from "@/lib/agent";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { plainError } from "@/lib/backups";
import { confirmUser } from "@/lib/confirmUser";
import { agentErrorMessage } from "@/lib/redirects";

export type RunBackupResult = { ok: true; taskId: string } | { ok: false; error: string };
export type ActionResult = { ok: true } | { ok: false; error: string };
export type PasswordResult = ({ ok: true } & BackupPassword) | { ok: false; error: string };

export async function runBackupAction(): Promise<RunBackupResult> {
  const s = await requireAdmin();
  try {
    const resp = await agent.backups.run();
    writeAudit({ actorId: s.userId, action: "backups.run", result: "ok" });
    return { ok: true, taskId: resp.task_id };
  } catch (e: unknown) {
    const msg = agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
    writeAudit({ actorId: s.userId, action: "backups.run", result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

export async function restoreBackupAction(snapshot: string, target: string): Promise<RunBackupResult> {
  const s = await requireAdmin();
  try {
    const resp = await agent.backups.restore(snapshot, target);
    writeAudit({ actorId: s.userId, action: "backups.restore", target: `${snapshot}->${target}`, result: "ok" });
    return { ok: true, taskId: resp.task_id };
  } catch (e: unknown) {
    const msg = agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
    writeAudit({
      actorId: s.userId,
      action: "backups.restore",
      target: `${snapshot}->${target}`,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

async function change(action: string, target: string | undefined, run: () => Promise<unknown>): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await run();
    writeAudit({ actorId: s.userId, action, target, result: "ok" });
    revalidatePath("/backups");
    return { ok: true };
  } catch (e: unknown) {
    const error = plainError(agentErrorMessage(e));
    writeAudit({ actorId: s.userId, action, target, result: "error", message: error });
    return { ok: false, error };
  }
}

export async function saveScheduleAction(c: BackupScheduleChange): Promise<ActionResult> {
  return change("backups.schedule", c.enabled ? `on, ${c.every}` : "off", () =>
    agent.backups.saveSchedule({ enabled: c.enabled, every: c.every, time: c.time, weekday: c.weekday, keep: c.keep }),
  );
}

function onlyPlace(p: BackupPlace): BackupPlace {
  return {
    address: String(p.address),
    bucket: String(p.bucket),
    folder: String(p.folder),
    region: String(p.region),
    access_key: String(p.access_key),
    secret_key: String(p.secret_key),
  };
}

export async function testOffsiteAction(place: BackupPlace): Promise<ActionResult> {
  return change("backups.offsite_test", String(place.address), () => agent.backups.testOffsite(onlyPlace(place)));
}

export async function saveOffsiteAction(place: BackupPlace): Promise<ActionResult> {
  return change("backups.offsite", String(place.address), () => agent.backups.saveOffsite(onlyPlace(place)));
}

export async function turnOffOffsiteAction(): Promise<ActionResult> {
  return change("backups.offsite", "off", () => agent.backups.turnOffOffsite());
}

export async function showBackupPasswordAction(password: string, totp: string): Promise<PasswordResult> {
  const s = await requireAdmin();
  const bad = await confirmUser(s, password, totp, "backup-password", "backups.password");
  if (bad) return { ok: false, error: bad };
  try {
    const shown = await agent.backups.password();
    writeAudit({ actorId: s.userId, action: "backups.password", result: "ok" });
    return { ok: true, ...shown };
  } catch (e: unknown) {
    return { ok: false, error: plainError(agentErrorMessage(e)) };
  }
}
