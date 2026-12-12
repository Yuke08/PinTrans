import { create } from "zustand";
import { DEFAULT_SETTINGS, type AppSettings } from "@/types";
import { fetchSettings, getShortcutErrors, persistSettings } from "@/lib/tauri";

interface SettingsStore {
  settings: AppSettings;
  loaded: boolean;
  resolvedTheme: "light" | "dark";
  shortcutErrors: Record<string, string>;
  init: () => Promise<void>;
  setSettings: (next: AppSettings, persist?: boolean) => Promise<void>;
  patchSettings: (partial: Partial<AppSettings>) => Promise<void>;
  applyThemeToDom: (theme: AppSettings["theme"]) => void;
}

function resolveSystemTheme(theme: AppSettings["theme"]): "light" | "dark" {
  if (theme === "light" || theme === "dark") return theme;
  if (
    typeof window !== "undefined" &&
    window.matchMedia("(prefers-color-scheme: light)").matches
  ) {
    return "light";
  }
  return "dark";
}

export const useSettingsStore = create<SettingsStore>((set, get) => ({
  settings: DEFAULT_SETTINGS,
  loaded: false,
  resolvedTheme: "dark",
  shortcutErrors: {},

  applyThemeToDom: (theme) => {
    const resolved = resolveSystemTheme(theme);
    document.documentElement.setAttribute("data-theme", resolved);
    set({ resolvedTheme: resolved });
  },

  init: async () => {
    const [remote, shortcutErrors] = await Promise.all([
      fetchSettings(),
      getShortcutErrors(),
    ]);
    const merged = remote ? { ...DEFAULT_SETTINGS, ...remote } : DEFAULT_SETTINGS;
    get().applyThemeToDom(merged.theme);
    set({ settings: merged, shortcutErrors, loaded: true });
  },

  setSettings: async (next, persist = true) => {
    get().applyThemeToDom(next.theme);
    set({ settings: next });
    if (persist) {
      const shortcutErrors = await persistSettings(next);
      set({ shortcutErrors });
    }
  },

  patchSettings: async (partial) => {
    const next = { ...get().settings, ...partial };
    await get().setSettings(next, true);
  },
}));
