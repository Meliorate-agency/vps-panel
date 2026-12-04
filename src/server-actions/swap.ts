"use server";

import { agent } from "@/lib/agent";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { agentErrorMessage } from "@/lib/redirects";

export type SwapResult = { ok: true; taskId: string } | { ok: false; error: string };

function wholeNumber(fd: FormData, name: string): number | null {
  const raw = fd.get(name);
  return typeof raw === "string" && /^\d{1,6}$/.test(raw) ? Number(raw) : null;
}

export async function setSwapAction(
  _prev: SwapResult | null,
  fd: FormData,
): Promise<SwapResult> {
  const s = await requireAdmin();
  const sizeMb = wholeNumber(fd, "size_mb");
  const swappiness = wholeNumber(fd, "swappiness");
  if (sizeMb === null) return { ok: false, error: "Pick a swap file size." };
  if (swappiness === null || swappiness > 200) {
    return { ok: false, error: "Swappiness must be between 0 and 200." };
  }
  const target = JSON.stringify({ size_mb: sizeMb, swappiness });
  try {
    const { task_id } = await agent.system.setSwap({ size_mb: sizeMb, swappiness });
    writeAudit({ actorId: s.userId, action: "system.swap.set", target, result: "ok" });
    return { ok: true, taskId: task_id };
  } catch (e: unknown) {
    const msg = agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
    writeAudit({
      actorId: s.userId,
      action: "system.swap.set",
      target,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}
