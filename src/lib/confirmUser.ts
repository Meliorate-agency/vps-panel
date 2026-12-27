import "server-only";
import { writeAudit } from "./audit";
import { verifyPassword } from "./crypto";
import { db } from "./db";
import { getClientIp } from "./getClientIp";
import { checkLogin, markLoginSucceeded, recordLoginAttempt } from "./rateLimit";
import { verifyTotp } from "./totp";

export function needsTotp(userId: number): boolean {
  const row = db().prepare(`SELECT totp_enabled FROM users WHERE id = ?`).get(userId) as { totp_enabled: number } | undefined;
  return !!row?.totp_enabled;
}

export async function confirmUser(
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
