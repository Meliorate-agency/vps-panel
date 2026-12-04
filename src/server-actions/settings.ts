"use server";

import { revalidatePath } from "next/cache";
import { agent } from "@/lib/agent";
import { db } from "@/lib/db";
import { requireAdmin } from "@/lib/auth";
import { writeAudit } from "@/lib/audit";
import { parseCidr } from "@/lib/ipMatch";
import { UPLOAD_LIMIT_KEY, UPLOAD_LIMIT_MAX_MB } from "@/lib/uploadLimit";
import { nsPairValue } from "@/lib/nsPair";
import { TAB_TITLE_KEY, tabTitleValue } from "@/lib/tabTitle";

export type ActionResult = { ok: true } | { ok: false; error: string };

const PLAIN_SETTING_KEYS = ["dns.ns_pair", "panel.ip_allowlist", "panel.session_ttl_minutes"];

export async function setSettingAction(key: string, value: string): Promise<ActionResult> {
  const s = await requireAdmin();
  if (!PLAIN_SETTING_KEYS.includes(key) || typeof value !== "string") {
    return { ok: false, error: "This setting cannot be changed here." };
  }
  if (key === "dns.ns_pair") {
    const [ns1 = "", ns2 = "", ...rest] = value.split(",");
    const pair = rest.length > 0 ? { error: "Two nameservers at most." } : nsPairValue(ns1, ns2);
    if ("error" in pair) return { ok: false, error: pair.error };
    value = pair.value;
  }
  if (key === "panel.ip_allowlist") {
    const entries = value
      .split(",")
      .map((e) => e.trim())
      .filter(Boolean);
    const bad = entries.find((e) => parseCidr(e) === null);
    if (bad !== undefined) {
      return {
        ok: false,
        error: `Not an IP address or CIDR range: ${bad.slice(0, 80)}. Separate entries with commas.`,
      };
    }
    value = entries.join(", ");
  }
  db()
    .prepare(
      `INSERT INTO settings (key, value) VALUES (?, ?)
       ON CONFLICT(key) DO UPDATE SET value = excluded.value`,
    )
    .run(key, value);
  writeAudit({ actorId: s.userId, action: "settings.set", target: key, result: "ok" });

  revalidatePath("/settings");

  if (key === "panel.ip_allowlist") {
    try {
      await agent.firewall.syncOperatorIgnoreip();
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      writeAudit({
        actorId: s.userId,
        action: "settings.set",
        target: `${key}.sync`,
        result: "error",
        message: msg,
      });
      return { ok: false, error: `Saved, but fail2ban was not updated: ${msg}. Save again to retry.` };
    }
  }

  return { ok: true };
}

export async function setPanelTimezoneAction(
  _prev: ActionResult | null,
  fd: FormData,
): Promise<ActionResult> {
  const s = await requireAdmin();
  const tz = String(fd.get("timezone") ?? "").trim();
  if (!tz) {
    return { ok: false, error: "timezone is required" };
  }
  try {
    new Intl.DateTimeFormat("en", { timeZone: tz });
  } catch {
    return {
      ok: false,
      error: `unknown timezone "${tz}". Use an IANA name like "Europe/Berlin", "America/New_York", or "UTC".`,
    };
  }
  db()
    .prepare(
      `INSERT INTO settings (key, value) VALUES (?, ?)
       ON CONFLICT(key) DO UPDATE SET value = excluded.value`,
    )
    .run("panel.timezone", tz);
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: "panel.timezone",
    result: "ok",
    message: tz,
  });
  revalidatePath("/", "layout");
  return { ok: true };
}

export async function setUploadLimitAction(next: string): Promise<ActionResult> {
  const s = await requireAdmin();
  const mb = Number(String(next).trim());
  if (!Number.isInteger(mb) || mb < 1 || mb > UPLOAD_LIMIT_MAX_MB) {
    return { ok: false, error: `Enter a whole number of MB from 1 to ${UPLOAD_LIMIT_MAX_MB}.` };
  }
  db()
    .prepare(
      `INSERT INTO settings (key, value) VALUES (?, ?)
       ON CONFLICT(key) DO UPDATE SET value = excluded.value`,
    )
    .run(UPLOAD_LIMIT_KEY, String(mb));
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: UPLOAD_LIMIT_KEY,
    result: "ok",
    message: `${mb} MB`,
  });
  revalidatePath("/settings");
  return { ok: true };
}

export async function setTabTitleAction(name: string): Promise<ActionResult> {
  const s = await requireAdmin();
  const r = tabTitleValue(String(name));
  if ("error" in r) return { ok: false, error: r.error };
  db()
    .prepare(
      `INSERT INTO settings (key, value) VALUES (?, ?)
       ON CONFLICT(key) DO UPDATE SET value = excluded.value`,
    )
    .run(TAB_TITLE_KEY, r.value);
  writeAudit({
    actorId: s.userId,
    action: "settings.set",
    target: TAB_TITLE_KEY,
    result: "ok",
    message: r.value || "(default)",
  });
  revalidatePath("/", "layout");
  return { ok: true };
}
