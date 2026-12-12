import React, { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { CaptureOverlay } from "@/pages/CaptureOverlay";
import { PinWindow } from "@/pages/PinWindow";
import { SettingsPage } from "@/pages/Settings";
import { useSettingsStore } from "@/stores/settingsStore";
import { isTauri } from "@/lib/tauri";
import type { AppSettings } from "@/types";

export const App: React.FC = () => {
  const { init, setSettings } = useSettingsStore();

  useEffect(() => {
    void init();
    if (!isTauri()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listen<AppSettings>("settings:updated", (event) => {
      void setSettings(event.payload, false);
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [init, setSettings]);

  const params = new URLSearchParams(window.location.search);
  const view = params.get("view");
  const path = window.location.pathname;

  if (view === "capture" || path.startsWith("/capture")) {
    return <CaptureOverlay />;
  }
  if (view === "pin" || path.startsWith("/pin")) {
    return <PinWindow />;
  }
  return <SettingsPage />;
};
