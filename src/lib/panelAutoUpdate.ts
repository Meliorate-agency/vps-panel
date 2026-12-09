import "server-only";
import { getSetting } from "./settings";
import { getPanelTimezone } from "./audit";

export const PANEL_AUTO_UPDATE_KEY = "panel.auto_update";

export type PanelAutoUpdateStatus = {
  enabled: boolean;
  lastCheck: string | null;
  lastResult: string | null;
  lastTaskId: string | null;
};

export function getPanelAutoUpdateStatus(): PanelAutoUpdateStatus {
  const enabled = getSetting(PANEL_AUTO_UPDATE_KEY, "1").trim() !== "0";
  const at = Number(getSetting(`${PANEL_AUTO_UPDATE_KEY}.checked_at`, ""));
  let lastCheck: string | null = null;
  if (Number.isFinite(at) && at > 0) {
    lastCheck = new Intl.DateTimeFormat("en-GB", {
      timeZone: getPanelTimezone(),
      day: "numeric",
      month: "short",
      year: "numeric",
      hour: "2-digit",
      minute: "2-digit",
      hour12: false,
    }).format(new Date(at * 1000));
  }
  return {
    enabled,
    lastCheck,
    lastResult: getSetting(`${PANEL_AUTO_UPDATE_KEY}.result`, "") || null,
    lastTaskId: getSetting(`${PANEL_AUTO_UPDATE_KEY}.task`, "") || null,
  };
}
