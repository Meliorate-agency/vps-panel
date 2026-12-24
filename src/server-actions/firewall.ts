"use server";

import { revalidatePath } from "next/cache";
import { agent, AgentError, type FailedByIp } from "@/lib/agent";
import { requireAdmin, requireSession } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { agentErrorMessage } from "@/lib/redirects";

export type ActionResult = { ok: true } | { ok: false; error: string };

export type PortActionResult =
  | { ok: true }
  | { ok: false; error: string; needsForce?: boolean; intent?: "allow" | "deny" };

export type EnableUfwResult = { ok: true } | { ok: false; error: string; limitedSsh?: boolean };

export async function firewallPortAction(
  _prev: PortActionResult | null,
  fd: FormData,
): Promise<PortActionResult> {
  const s = await requireAdmin();
  const intent = String(fd.get("intent") ?? "");
  const port = Number(fd.get("port"));
  const proto = String(fd.get("proto") ?? "tcp");
  if (!Number.isFinite(port) || port < 1 || port > 65535) {
    return { ok: false, error: "port must be 1-65535" };
  }
  if (intent !== "allow" && intent !== "deny") {
    return { ok: false, error: "intent must be allow or deny" };
  }
  const forced = fd.get("force") === "1";
  try {
    if (intent === "allow") {
      await agent.firewall.allow(port, proto, forced);
    } else {
      await agent.firewall.deny(port, proto, forced);
    }
    writeAudit({
      actorId: s.userId,
      action: `firewall.${intent}`,
      target: `${port}/${proto}`,
      result: "ok",
      message: forced ? "done after confirming the agent's warning" : undefined,
    });
    revalidatePath("/firewall");
    return { ok: true };
  } catch (e: unknown) {
    const error = agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
    if (!forced && e instanceof AgentError && e.status === 409) {
      return { ok: false, error, needsForce: true, intent };
    }
    return { ok: false, error };
  }
}

function failed(
  actorId: number,
  action: string,
  target: string | undefined,
  e: unknown,
): ActionResult {
  const msg = e instanceof Error ? e.message : String(e);
  writeAudit({ actorId, action, target, result: "error", message: msg });
  return { ok: false, error: msg };
}

export async function unbanIpAction(jail: string, ip: string): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await agent.firewall.unban(jail, ip);
  } catch (e: unknown) {
    return failed(s.userId, "fail2ban.unban", `${jail}:${ip}`, e);
  }
  writeAudit({ actorId: s.userId, action: "fail2ban.unban", target: `${jail}:${ip}`, result: "ok" });
  revalidatePath("/firewall");
  return { ok: true };
}

export async function unbanAllAction(jail: string): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await agent.firewall.unbanAll(jail);
  } catch (e: unknown) {
    revalidatePath("/firewall");
    return failed(s.userId, "fail2ban.unban_all", jail, e);
  }
  writeAudit({
    actorId: s.userId,
    action: "fail2ban.unban_all",
    target: jail,
    result: "ok",
  });
  revalidatePath("/firewall");
  return { ok: true };
}

export async function fetchFailedByIpAction(
  jail: string,
): Promise<{ ok: true; rows: FailedByIp[] } | { ok: false; error: string }> {
  await requireSession();
  try {
    return { ok: true, rows: await agent.firewall.failedByIp(jail) };
  } catch (e: unknown) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function enableUfwAction(
  _prev: EnableUfwResult | null,
  fd: FormData,
): Promise<EnableUfwResult> {
  const s = await requireAdmin();
  const sshFrom =
    fd.get("open_ssh") === "1" ? "anywhere" : fd.get("keep_ssh_rules") === "1" ? "rules" : "ask";
  try {
    await agent.firewall.enable(sshFrom);
  } catch (e: unknown) {
    if (sshFrom === "ask" && e instanceof AgentError && e.status === 409) {
      const error = agentErrorMessage(e).replace(/^conflict: /, "");
      return { ok: false, error, limitedSsh: true };
    }
    return failed(s.userId, "firewall.enable", undefined, e);
  }
  writeAudit({ actorId: s.userId, action: "firewall.enable", result: "ok" });
  revalidatePath("/firewall");
  return { ok: true };
}

export async function restartFail2banAction(): Promise<ActionResult> {
  const s = await requireAdmin();
  try {
    await agent.services.action("fail2ban", "restart");
  } catch (e: unknown) {
    return failed(s.userId, "fail2ban.restart", "service", e);
  }
  writeAudit({
    actorId: s.userId,
    action: "fail2ban.restart",
    target: "service",
    result: "ok",
  });
  revalidatePath("/firewall");
  return { ok: true };
}

export async function toggleFail2banAction(currentlyActive: boolean): Promise<ActionResult> {
  const s = await requireAdmin();
  const target = currentlyActive ? "off" : "on";
  try {
    if (currentlyActive) {
      await agent.services.action("fail2ban", "stop");
      await agent.services.action("fail2ban", "disable");
    } else {
      await agent.services.action("fail2ban", "enable");
      await agent.services.action("fail2ban", "start");
    }
    writeAudit({
      actorId: s.userId,
      action: "fail2ban.toggle",
      target,
      result: "ok",
    });
  } catch (e: unknown) {
    revalidatePath("/firewall");
    return failed(s.userId, "fail2ban.toggle", target, e);
  }
  revalidatePath("/firewall");
  return { ok: true };
}
