export const TAB_TITLE_KEY = "panel.tab_title";
export const DEFAULT_TAB_TITLE = "Bolt Panel";
export const MAX_TAB_TITLE = 60;

export function tabTitleOrDefault(stored: string): string {
  return stored.trim() || DEFAULT_TAB_TITLE;
}

export function tabTitleValue(input: string): { value: string } | { error: string } {
  const name = input.replace(/\s+/g, " ").trim();
  if (name.length > MAX_TAB_TITLE) {
    return { error: `Keep the name to ${MAX_TAB_TITLE} characters; browsers cut tab titles short anyway.` };
  }
  if (/[\u0000-\u001f\u007f]/.test(name)) return { error: "The name can't contain control characters." };
  if (name.includes("%s")) return { error: "Leave out %s: the page title template uses it as a placeholder." };
  return { value: name === DEFAULT_TAB_TITLE ? "" : name };
}
