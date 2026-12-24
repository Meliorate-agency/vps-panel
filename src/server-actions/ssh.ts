"use server";

import { revalidatePath } from "next/cache";
import { agent, AgentError, type SshRootLogin } from "@/lib/agent";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { agentErrorMessage } from "@/lib/redirects";

export type ActionResult = { ok: true } | { ok: false; error: string };

async function isKnownSystemUser(name: string): Promise<boolean> {
  if (!name) return false;
  try {
    const list = await agent.system.users();
    return list.some((u) => u.name === name);
  } catch {
    return true;
  }
}

const ROOT_LOGIN_MODES: readonly SshRootLogin[] = [
  "yes",
  "prohibit-password",
  "forced-commands-only",
  "no",
];

export type SshConfigResult =
  | { ok: true }
  | { ok: false; error: string; needsForce?: boolean };

export async function setSshServerConfigAction(
  _prev: SshConfigResult | null,
  fd: FormData,
): Promise<SshConfigResult> {
  const s = await requireAdmin();
  const str = (k: string) => String(fd.get(k) ?? "").trim();

  const body: {
    port?: number;
    idle_timeout_minutes?: number;
    password_auth?: boolean;
    permit_root_login?: SshRootLogin;
  } = {};
  const portRaw = str("port");
  if (portRaw && portRaw !== str("current_port")) {
    const p = Number(portRaw);
    if (!Number.isInteger(p) || p < 1 || p > 65535) {
      return { ok: false, error: "port must be an integer between 1 and 65535" };
    }
    body.port = p;
  }
  const idleRaw = str("idle_timeout_minutes");
  if (idleRaw && idleRaw !== str("current_idle_timeout_minutes")) {
    const m = Number(idleRaw);
    if (!Number.isInteger(m) || m < 0 || m > 1440) {
      return { ok: false, error: "idle timeout must be 0..1440 minutes" };
    }
    body.idle_timeout_minutes = m;
  }
  const passwordAuth = fd.get("password_auth") === "on";
  if (passwordAuth !== (str("current_password_auth") === "1")) {
    body.password_auth = passwordAuth;
  }
  const rootLogin = str("permit_root_login");
  if (rootLogin && rootLogin !== str("current_permit_root_login")) {
    if (!ROOT_LOGIN_MODES.includes(rootLogin as SshRootLogin)) {
      return { ok: false, error: "unknown root login mode" };
    }
    body.permit_root_login = rootLogin as SshRootLogin;
  }
  if (Object.keys(body).length === 0) {
    return { ok: false, error: "Nothing changed." };
  }

  const forced = fd.get("force") === "1";
  try {
    await agent.ssh.setConfig(forced ? { ...body, force: true } : body);
    writeAudit({
      actorId: s.userId,
      action: "ssh.config.set",
      target: JSON.stringify(body),
      result: "ok",
      message: forced ? "applied after confirming the agent's warning" : undefined,
    });
    revalidatePath("/settings");
    revalidatePath("/users");
    revalidatePath("/setup");
    return { ok: true };
  } catch (e: unknown) {
    const msg = agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
    if (
      e instanceof AgentError &&
      e.status === 409 &&
      !forced &&
      (body.password_auth !== undefined || body.permit_root_login !== undefined) &&
      !/already in use/.test(msg)
    ) {
      return { ok: false, error: msg, needsForce: true };
    }
    writeAudit({
      actorId: s.userId,
      action: "ssh.config.set",
      target: JSON.stringify(body),
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export type KeyChangeResult =
  | { ok: true }
  | { ok: false; error: string; needsForce?: boolean };

function keyChangeError(e: unknown): string {
  return agentErrorMessage(e).replace(/^(conflict|invalid input): /, "");
}

function isLockoutWarning(e: unknown, msg: string): boolean {
  return e instanceof AgentError && e.status === 409 && /log in over SSH after this change/.test(msg);
}

export async function addSshKeyAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const user = String(fd.get("user") ?? "").trim();
  const key = String(fd.get("key") ?? "").trim();
  const label = String(fd.get("label") ?? "").trim() || undefined;
  if (!(await isKnownSystemUser(user))) {
    return { ok: false, error: `no such Linux user: ${user || "(empty)"}` };
  }
  try {
    await agent.ssh.add({ user, key, label });
    writeAudit({ actorId: s.userId, action: "ssh.keys.add", target: user, result: "ok" });
    revalidatePath("/ssh-keys");
    revalidatePath("/setup");
    return { ok: true };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({ actorId: s.userId, action: "ssh.keys.add", target: user, result: "error", message: msg });
    return { ok: false, error: msg };
  }
}

export async function removeSshKeyAction(
  user: string,
  fp: string,
  purgeKeypair?: string,
  force = false,
): Promise<KeyChangeResult> {
  const s = await requireAdmin();
  try {
    await agent.ssh.remove(fp, user, purgeKeypair, force);
  } catch (e: unknown) {
    const msg = keyChangeError(e);
    if (!force && isLockoutWarning(e, msg)) return { ok: false, error: msg, needsForce: true };
    writeAudit({
      actorId: s.userId,
      action: "ssh.keys.remove",
      target: `${user}/${fp}`,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
  writeAudit({
    actorId: s.userId,
    action: "ssh.keys.remove",
    target: `${user}/${fp}`,
    result: "ok",
    message:
      [
        purgeKeypair && `purged keypair files ~/.ssh/${purgeKeypair} (+ .pub, config Host block)`,
        force && "removed after confirming the agent's warning",
      ]
        .filter(Boolean)
        .join("; ") || undefined,
  });
  revalidatePath("/ssh-keys");
  return { ok: true };
}

export async function fetchSshPublicKeyAction(
  user: string,
  fp: string,
): Promise<{ ok: true; content: string } | { ok: false; error: string }> {
  const s = await requireAdmin();
  try {
    const resp = await agent.ssh.getPublicKey(fp, user);
    writeAudit({
      actorId: s.userId,
      action: "ssh.keys.view_public",
      target: `${user}/${fp}`,
      result: "ok",
    });
    return { ok: true, content: resp.content };
  } catch (e) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

export async function fetchSshPrivateKeyAction(
  user: string,
  name: string,
): Promise<{ ok: true; content: string } | { ok: false; error: string }> {
  const s = await requireAdmin();
  try {
    const resp = await agent.ssh.getPrivateKey(user, name);
    writeAudit({
      actorId: s.userId,
      action: "ssh.keys.view_private",
      target: `${user}/${name}`,
      result: "ok",
    });
    return { ok: true, content: resp.content };
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "ssh.keys.view_private",
      target: `${user}/${name}`,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export async function updateSshPublicKeyAction(
  user: string,
  fp: string,
  content: string,
  force = false,
): Promise<
  { ok: true; fingerprint: string | null } | { ok: false; error: string; needsForce?: boolean }
> {
  const s = await requireAdmin();
  try {
    const resp = await agent.ssh.updatePublicKey(fp, user, content, force);
    writeAudit({
      actorId: s.userId,
      action: "ssh.keys.update_public",
      target: `${user}/${fp}`,
      result: "ok",
      message: resp.fingerprint ? `new_fp=${resp.fingerprint}` : undefined,
    });
    revalidatePath("/ssh-keys");
    return { ok: true, fingerprint: resp.fingerprint };
  } catch (e) {
    const msg = keyChangeError(e);
    if (!force && isLockoutWarning(e, msg)) return { ok: false, error: msg, needsForce: true };
    writeAudit({
      actorId: s.userId,
      action: "ssh.keys.update_public",
      target: `${user}/${fp}`,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

type FileFetchResult =
  | { ok: true; content: string; seen?: string }
  | { ok: false; error: string };

async function fetchSshFile(
  user: string,
  which: "authorized_keys" | "config",
): Promise<FileFetchResult> {
  await requireAdmin();
  try {
    const resp =
      which === "authorized_keys"
        ? await agent.ssh.getAuthorizedKeysFile(user)
        : await agent.ssh.getConfigFile(user);
    return { ok: true, content: resp.content, seen: resp.seen };
  } catch (e) {
    return { ok: false, error: keyChangeError(e) };
  }
}

async function saveSshFile(
  user: string,
  which: "authorized_keys" | "config",
  content: string,
  seen?: string,
  force = false,
): Promise<KeyChangeResult> {
  const s = await requireAdmin();
  try {
    if (which === "authorized_keys") {
      await agent.ssh.putAuthorizedKeysFile(user, content, seen, force);
    } else {
      await agent.ssh.putConfigFile(user, content, seen);
    }
    writeAudit({
      actorId: s.userId,
      action: `ssh.files.${which}.write`,
      target: user,
      result: "ok",
      message: `${content.length} bytes${force ? ", after confirming the agent's warning" : ""}`,
    });
    revalidatePath("/ssh-keys");
    return { ok: true };
  } catch (e) {
    const msg = keyChangeError(e);
    if (!force && isLockoutWarning(e, msg)) return { ok: false, error: msg, needsForce: true };
    writeAudit({
      actorId: s.userId,
      action: `ssh.files.${which}.write`,
      target: user,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

export async function fetchAuthorizedKeysFileAction(user: string) {
  return fetchSshFile(user, "authorized_keys");
}
export async function saveAuthorizedKeysFileAction(
  user: string,
  content: string,
  seen?: string,
  force?: boolean,
) {
  return saveSshFile(user, "authorized_keys", content, seen, force);
}
export async function fetchSshConfigFileAction(user: string) {
  return fetchSshFile(user, "config");
}
export async function saveSshConfigFileAction(user: string, content: string, seen?: string) {
  return saveSshFile(user, "config", content, seen);
}

export async function updateSshPrivateKeyAction(
  user: string,
  name: string,
  content: string,
): Promise<{ ok: true } | { ok: false; error: string }> {
  const s = await requireAdmin();
  try {
    await agent.ssh.updatePrivateKey(user, name, content);
    writeAudit({
      actorId: s.userId,
      action: "ssh.keys.update_private",
      target: `${user}/${name}`,
      result: "ok",
    });
    revalidatePath("/ssh-keys");
    return { ok: true };
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "ssh.keys.update_private",
      target: `${user}/${name}`,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}

const KEYPAIR_NAME_RE = /^[a-z0-9][a-z0-9_-]{0,30}[a-z0-9]$/;

export type GenerateKeypairResult =
  | { ok: true; publicKey: string; privateKeyPath: string; publicKeyPath: string }
  | { ok: false; error: string };

export async function generateSshKeypairAction(
  _prev: GenerateKeypairResult | null,
  fd: FormData,
): Promise<GenerateKeypairResult> {
  const s = await requireAdmin();
  const user = String(fd.get("user") ?? "").trim();
  const name = String(fd.get("name") ?? "").trim().toLowerCase();

  if (!KEYPAIR_NAME_RE.test(name)) {
    return {
      ok: false,
      error:
        "Keypair name must be lowercase letters / digits / `_` / `-`, 2-32 chars, no spaces.",
    };
  }
  if (!(await isKnownSystemUser(user))) {
    return { ok: false, error: `no such Linux user: ${user || "(empty)"}` };
  }

  try {
    const resp = await agent.ssh.generateKeypair({ user, name });
    writeAudit({
      actorId: s.userId,
      action: "ssh.keypair.generate",
      target: `${user}/${name}`,
      result: "ok",
    });
    revalidatePath("/ssh-keys");
    return {
      ok: true,
      publicKey: resp.public_key,
      privateKeyPath: resp.private_key_path,
      publicKeyPath: resp.public_key_path,
    };
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    writeAudit({
      actorId: s.userId,
      action: "ssh.keypair.generate",
      target: `${user}/${name}`,
      result: "error",
      message: msg,
    });
    return { ok: false, error: msg };
  }
}
