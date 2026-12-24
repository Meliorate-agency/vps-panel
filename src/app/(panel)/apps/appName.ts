export const APP_NAME_PATTERN = "[a-z0-9][a-z0-9\\-]{0,30}[a-z0-9]";

export function isAppName(name: string): boolean {
  return /^[a-z0-9][a-z0-9-]{0,30}[a-z0-9]$/.test(name);
}

export function isPanelAppFolder(dir: string): boolean {
  const rest = dir.startsWith("/srv/apps/") ? dir.slice("/srv/apps/".length).replace(/\/+$/, "") : "";
  return rest !== "" && rest.split("/").every((part) => part !== "" && part !== "." && part !== "..");
}
