"use server";

import { revalidatePath } from "next/cache";
import { agent, agentRequest } from "@/lib/agent";
import { db } from "@/lib/db";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { NOTIFICATION_EVENTS } from "@/lib/notificationEvents";
import { setSetting } from "@/lib/settings";
import { agentErrorMessage } from "@/lib/redirects";

export type ActionResult = { ok: true } | { ok: false; error: string };

const EMAIL_RE = /^[^\s@,<>]+@[^\s@,<>]+\.[^\s@,<>]+$/;
const CHAT_ID_RE = /^-?\d{1,20}$/;
const BOT_TOKEN_RE = /^\d+:[A-Za-z0-9_-]{20,}$/;

function validTarget(channel: string, target: string): string | null {
  if (channel === "email") return EMAIL_RE.test(target) ? null : "not a valid email address";
  if (channel === "agent") {
    return target.startsWith("https://") ? null : "The address has to start with https://.";
  }
  if (channel === "telegram") {
    return CHAT_ID_RE.test(target) ? null : "the Telegram user ID is a number, like 123456789";
  }
  try {
    const u = new URL(target);
    return u.protocol === "https:" || u.protocol === "http:" ? null : "webhook must be an http(s) URL";
  } catch {
    return "webhook must be an http(s) URL";
  }
}

export async function addNotificationAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const channel = String(fd.get("channel") ?? "");
  const target = String(fd.get("target") ?? "").trim();
  const known = new Set<string>(NOTIFICATION_EVENTS.map((e) => e.id));
  const events = fd
    .getAll("events")
    .map(String)
    .filter((e) => known.has(e))
    .join(",");
  if (!["email", "webhook", "telegram", "agent"].includes(channel)) {
    return { ok: false, error: "channel must be email, webhook, telegram or agent" };
  }
  if (!target) return { ok: false, error: "target required" };
  const bad = validTarget(channel, target);
  if (bad) return { ok: false, error: bad };
  let secret: string | null = null;
  if (channel === "telegram") {
    secret = String(fd.get("secret") ?? "").trim();
    if (!BOT_TOKEN_RE.test(secret)) {
      return { ok: false, error: "the bot token looks like 123456789:AAH... (from @BotFather)" };
    }
  }
  if (channel === "agent") {
    secret = String(fd.get("secret") ?? "").trim();
    try {
      await agent.notifications.check(channel, target, secret);
    } catch (e: unknown) {
      return { ok: false, error: agentErrorMessage(e).replace(/^invalid input: /, "") };
    }
  }
  const logLines = channel === "email" || fd.get("log_lines") === "on" ? 1 : 0;
  db()
    .prepare(`INSERT INTO notifications (channel, target, events, secret, log_lines) VALUES (?, ?, ?, ?, ?)`)
    .run(channel, target, events, secret, logLines);
  writeAudit({ actorId: s.userId, action: "notifications.add", target: `${channel}:${target}`, result: "ok" });
  revalidatePath("/notifications");
  return { ok: true };
}

export async function deleteNotificationAction(id: number): Promise<void> {
  const s = await requireAdmin();
  db().prepare(`DELETE FROM notifications WHERE id = ?`).run(id);
  writeAudit({ actorId: s.userId, action: "notifications.delete", target: String(id), result: "ok" });
  revalidatePath("/notifications");
}

export async function testNotificationAction(id: number): Promise<ActionResult> {
  const s = await requireAdmin();
  const row = db()
    .prepare(`SELECT channel, target, secret FROM notifications WHERE id = ?`)
    .get(id) as { channel: string; target: string; secret: string | null } | undefined;
  if (!row) return { ok: false, error: "channel not found" };
  try {
    await agentRequest({
      method: "POST",
      path: "/notifications/test",
      body: { id, channel: row.channel, target: row.target, secret: row.secret },
    });
    writeAudit({ actorId: s.userId, action: "notifications.test", target: `${row.channel}:${row.target}`, result: "ok" });
    return { ok: true };
  } catch (e: unknown) {
    const msg = agentErrorMessage(e).replace(/^invalid input: /, "");
    writeAudit({
      actorId: s.userId,
      action: "notifications.test",
      target: `${row.channel}:${row.target}`,
      result: "error",
      message: msg,
    });
    const hint = /chat not found/i.test(msg) ? ". Open the bot in Telegram, press Start, then test again." : "";
    return { ok: false, error: msg + hint };
  } finally {
    revalidatePath("/notifications");
  }
}

export async function setLogLinesAction(id: number, on: boolean): Promise<void> {
  const s = await requireAdmin();
  const row = db().prepare(`SELECT channel, target FROM notifications WHERE id = ?`).get(id) as
    | { channel: string; target: string }
    | undefined;
  if (!row || row.channel === "email") return;
  db().prepare(`UPDATE notifications SET log_lines = ? WHERE id = ?`).run(on ? 1 : 0, id);
  writeAudit({
    actorId: s.userId,
    action: "notifications.log_lines",
    target: `${row.channel}:${row.target}`,
    result: "ok",
    message: on ? "on" : "off",
  });
  revalidatePath("/notifications");
}

export async function setEmailFromAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const from = String(fd.get("email_from") ?? "").trim().toLowerCase();
  if (!from) return { ok: false, error: "pick a mailbox" };
  const list = await agent.mail.listMailboxes().catch(() => null);
  if (!list) return { ok: false, error: "could not read the mailbox list from the agent" };
  if (!list.mailboxes.some((m) => m.email.toLowerCase() === from)) {
    return { ok: false, error: `${from} is not a mailbox on this server` };
  }
  setSetting("notifications.email_from", from);
  writeAudit({ actorId: s.userId, action: "notifications.email_from", target: from, result: "ok" });
  revalidatePath("/notifications");
  return { ok: true };
}
