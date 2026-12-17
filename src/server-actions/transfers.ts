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
import { TransferError, accept, decline, discardIncoming, peerOf, preflight, retryIncoming, send } from "@/lib/transfers/flow";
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

export async function sendTransferAction(input: {
  networkId: string;
  to: string;
  selection: TransferSelection;
  password: string;
  totp: string;
}): Promise<{ ok: true; id: string } | Fail> {
  const s = await requireAdmin();
  const sel = cleanSelection(input.selection);
  if (typeof sel === "string") return { ok: false, error: sel };
  const ip = await getClientIp();
  const key = `transfer-send:${s.email}`;
  const rate = checkLogin(ip, key);
  if (!rate.allowed) return { ok: false, error: rate.reason };
  const attempt = recordLoginAttempt(ip, key, false);
  const user = db()
    .prepare(`SELECT password_hash, totp_secret, totp_enabled FROM users WHERE id = ?`)
    .get(s.userId) as { password_hash: string; totp_secret: string | null; totp_enabled: number } | undefined;
  if (!user || !(await verifyPassword(user.password_hash, String(input.password ?? "")))) {
    writeAudit({ actorId: s.userId, action: "transfer.send", result: "error", message: "wrong password" });
    return { ok: false, error: "The password is wrong." };
  }
  if (user.totp_enabled) {
    const step = user.totp_secret ? verifyTotp(user.totp_secret, String(input.totp ?? "").trim()) : null;
    const fresh =
      step !== null &&
      db().prepare(`UPDATE users SET totp_last_step = ? WHERE id = ? AND totp_last_step < ?`).run(step, s.userId, step).changes === 1;
    if (!fresh) {
      writeAudit({ actorId: s.userId, action: "transfer.send", result: "error", message: "bad 2FA code" });
      return { ok: false, error: step === null ? "The two-factor code is wrong." : "That code was already used - wait for the next one." };
    }
  }
  markLoginSucceeded(attempt);
  try {
    const id = await send(input.networkId, input.to, sel, s.userId);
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
