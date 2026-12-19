"use server";

import { revalidatePath } from "next/cache";
import { agent } from "@/lib/agent";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { db } from "@/lib/db";
import { verifyPassword } from "@/lib/crypto";
import { verifyTotp } from "@/lib/totp";
import { checkLogin, markLoginSucceeded, recordLoginAttempt } from "@/lib/rateLimit";
import { getClientIp } from "@/lib/getClientIp";
import { agentErrorMessage } from "@/lib/redirects";
import { TransferError, accept, decline, discardIncoming, peerOf, preflight, retryIncoming, send, syncMail } from "@/lib/transfers/flow";
import { pointDns, pointDnsBack, removeFromOld } from "@/lib/transfers/cutover";
import {
  cleanSelection,
  type TransferCheck,
  type TransferInventory,
  type TransferManifest,
  type TransferSelection,
} from "@/lib/transfers/types";

type Fail = { ok: false; error: string };

function errText(e: unknown): string {
  if (e instanceof TransferError) return e.message;
  return agentErrorMessage(e).replace(/^(conflict|invalid input|not found): /, "");
}

export type TransferInventoryResult =
  | { ok: true; inventory: TransferInventory; totpRequired: boolean; target: { name: string; url: string } }
  | Fail;

export async function loadTransferInventoryAction(networkId: string, to: string): Promise<TransferInventoryResult> {
  const s = await requireAdmin();
  try {
    const { member } = peerOf(networkId, to);
    const inventory = await agent.transfers.inventory();
    const row = db().prepare(`SELECT totp_enabled FROM users WHERE id = ?`).get(s.userId) as { totp_enabled: number } | undefined;
    return { ok: true, inventory, totpRequired: !!row?.totp_enabled, target: { name: member.live_name || member.name, url: member.url } };
  } catch (e) {
    return { ok: false, error: errText(e) };
  }
}

export type TransferCheckResult = { ok: true; manifest: TransferManifest; check: TransferCheck } | Fail;

export async function checkTransferAction(networkId: string, to: string, selection: TransferSelection): Promise<TransferCheckResult> {
  await requireAdmin();
  const sel = cleanSelection(selection);
  if (typeof sel === "string") return { ok: false, error: sel };
  try {
    const r = await preflight(networkId, to, sel);
    return { ok: true, ...r };
  } catch (e) {
    return { ok: false, error: errText(e) };
  }
}

async function confirmUser(
  s: { userId: number; email: string },
  password: string,
  totp: string,
  bucket: string,
  action: string,
): Promise<string | null> {
  const ip = await getClientIp();
  const key = `${bucket}:${s.email}`;
  const rate = checkLogin(ip, key);
  if (!rate.allowed) return rate.reason;
  const attempt = recordLoginAttempt(ip, key, false);
  const user = db()
    .prepare(`SELECT password_hash, totp_secret, totp_enabled FROM users WHERE id = ?`)
    .get(s.userId) as { password_hash: string; totp_secret: string | null; totp_enabled: number } | undefined;
  if (!user || !(await verifyPassword(user.password_hash, String(password ?? "")))) {
    writeAudit({ actorId: s.userId, action, result: "error", message: "wrong password" });
    return "The password is wrong.";
  }
  if (user.totp_enabled) {
    const step = user.totp_secret ? verifyTotp(user.totp_secret, String(totp ?? "").trim()) : null;
    const fresh =
      step !== null &&
      db().prepare(`UPDATE users SET totp_last_step = ? WHERE id = ? AND totp_last_step < ?`).run(step, s.userId, step).changes === 1;
    if (!fresh) {
      writeAudit({ actorId: s.userId, action, result: "error", message: "bad 2FA code" });
      return step === null ? "The two-factor code is wrong." : "That code was already used - wait for the next one.";
    }
  }
  markLoginSucceeded(attempt);
  return null;
}

export async function sendTransferAction(input: {
  networkId: string;
  to: string;
  selection: TransferSelection;
  redirectDns?: boolean;
  password: string;
  totp: string;
}): Promise<{ ok: true; id: string } | Fail> {
  const s = await requireAdmin();
  const sel = cleanSelection(input.selection);
  if (typeof sel === "string") return { ok: false, error: sel };
  const bad = await confirmUser(s, input.password, input.totp, "transfer-send", "transfer.send");
  if (bad) return { ok: false, error: bad };
  try {
    const id = await send(input.networkId, input.to, sel, s.userId, input.redirectDns === true);
    revalidatePath("/networks");
    return { ok: true, id };
  } catch (e) {
    return { ok: false, error: errText(e) };
  }
}

async function answer(fn: (id: string, actor: number) => Promise<void>, id: string): Promise<{ ok: true } | Fail> {
  const s = await requireAdmin();
  try {
    await fn(id, s.userId);
    revalidatePath("/networks");
    return { ok: true };
  } catch (e) {
    return { ok: false, error: errText(e) };
  }
}

export async function acceptTransferAction(id: string): Promise<{ ok: true } | Fail> {
  return answer((x, actor) => accept(x, actor, "panel"), id);
}

export async function declineTransferAction(id: string): Promise<{ ok: true } | Fail> {
  return answer((x, actor) => decline(x, actor, "panel"), id);
}

export async function retryTransferAction(id: string): Promise<{ ok: true } | Fail> {
  return answer(retryIncoming, id);
}

export async function discardTransferAction(id: string): Promise<{ ok: true } | Fail> {
  return answer(discardIncoming, id);
}

export async function pointDnsAction(id: string): Promise<{ ok: true; changed: number; missing: string[] } | Fail> {
  const s = await requireAdmin();
  try {
    const r = await pointDns(id, s.userId);
    revalidatePath("/networks");
    return { ok: true, ...r };
  } catch (e) {
    return { ok: false, error: errText(e) };
  }
}

export async function pointDnsBackAction(id: string): Promise<{ ok: true } | Fail> {
  return answer(async (x, actor) => {
    await pointDnsBack(x, actor);
  }, id);
}

export async function syncMailAction(id: string): Promise<{ ok: true } | Fail> {
  return answer(async (x, actor) => {
    await syncMail(x, actor);
  }, id);
}

export async function removeFromOldAction(input: {
  id: string;
  withZones: boolean;
  password: string;
  totp: string;
}): Promise<{ ok: true; taskId: string } | Fail> {
  const s = await requireAdmin();
  const bad = await confirmUser(s, input.password, input.totp, "transfer-remove", "transfer.remove_source");
  if (bad) return { ok: false, error: bad };
  try {
    const taskId = await removeFromOld(input.id, !!input.withZones, s.userId);
    revalidatePath("/networks");
    return { ok: true, taskId };
  } catch (e) {
    return { ok: false, error: errText(e) };
  }
}
