export const PANEL_ACCESS_KEY = "panel.access_allowlist";

export function splitEntries(raw: string): string[] {
  return [...new Set(raw.split(/[\s,]+/).map((s) => s.trim()).filter(Boolean))];
}
