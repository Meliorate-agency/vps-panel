"use server";

import { agent, type UpdateCheckResult } from "@/lib/agent";
import { requireAdmin, requireSession } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { agentErrorMessage } from "@/lib/redirects";
import { setSetting } from "@/lib/settings";
import { PANEL_AUTO_UPDATE_KEY } from "@/lib/panelAutoUpdate";
import { revalidatePath } from "next/cache";

export type CheckResult =
  | { ok: true; data: UpdateCheckResult }
  | { ok: false; error: string };

export type TriggerResult =
  | { ok: true; taskId: string }
  | { ok: false; error: string };

export async function checkUpdateAction(): Promise<CheckResult> {
  await requireSession();
  try {
    const data = await agent.system.updateCheck();
    return { ok: true, data };
  } catch (e) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function triggerUpdateAction(): Promise<TriggerResult> {
  const s = await requireAdmin();
  try {
    const accepted = await agent.system.selfUpdate();
    writeAudit({
      actorId: s.userId,
      action: "system.self-update",
      target: accepted.task_id,
      result: "ok",
    });
    return { ok: true, taskId: accepted.task_id };
  } catch (e) {
    const msg = agentErrorMessage(e).replace(/^conflict: /, "");
    writeAudit({
      actorId: s.userId,
      action: "system.self-update",
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export async function setPanelAutoUpdateAction(enabled: boolean): Promise<void> {
  const s = await requireAdmin();
  setSetting(PANEL_AUTO_UPDATE_KEY, enabled ? "1" : "0");
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: PANEL_AUTO_UPDATE_KEY,
    result: "ok",
    message: enabled ? "on" : "off",
  });
  revalidatePath("/settings");
}
