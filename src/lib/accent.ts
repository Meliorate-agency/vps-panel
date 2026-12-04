import "server-only";
import { getSetting } from "./settings";
import { DEFAULT_TAB_TITLE, TAB_TITLE_KEY, tabTitleOrDefault } from "./tabTitle";
import {
  DEFAULT_CONFIG,
  parseThemeConfig,
  parseThemeLibrary,
  type SavedTheme,
  type ThemeConfig,
} from "./theme";

export const THEME_SETTING_KEY = "panel.theme";
export const THEME_LIBRARY_SETTING_KEY = "panel.themes";
export const ACCENT_SETTING_KEY = "panel.accent";

export function getThemeConfig(): ThemeConfig {
  if (process.env.NEXT_PHASE === "phase-production-build") {
    return { ...DEFAULT_CONFIG };
  }
  try {
    const raw = getSetting(THEME_SETTING_KEY, "");
    if (raw) return parseThemeConfig(raw);
    const legacy = getSetting(ACCENT_SETTING_KEY, "");
    if (legacy) return parseThemeConfig(legacy);
    return { ...DEFAULT_CONFIG };
  } catch {
    return { ...DEFAULT_CONFIG };
  }
}

export function getTabTitle(): string {
  if (process.env.NEXT_PHASE === "phase-production-build") return DEFAULT_TAB_TITLE;
  try {
    return tabTitleOrDefault(getSetting(TAB_TITLE_KEY, ""));
  } catch {
    return DEFAULT_TAB_TITLE;
  }
}

export function getThemeLibrary(): SavedTheme[] {
  try {
    const raw = getSetting(THEME_LIBRARY_SETTING_KEY, "");
    return raw ? parseThemeLibrary(raw) : [];
  } catch {
    return [];
  }
}
