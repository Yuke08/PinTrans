import React, { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { AppBrandMark, Icon, type IconName } from "@/components/Icons";
import { BrandMark, type BrandKey } from "@/components/BrandMarks";
import { ReleaseNotesView } from "@/components/ReleaseNotesView";
import { flushPendingSettingsPersist, useSettingsStore } from "@/stores/settingsStore";
import { translate } from "@/i18n";
import {
  checkForUpdate,
  deleteOcrModel,
  deleteWeChatOcrRuntime,
  detectWeChatOcr,
  downloadAndInstallUpdate,
  downloadOcrModel,
  downloadWeChatOcrRuntime,
  getAppVersion,
  getCachedUpdate,
  isTauri,
  listOcrModels,
  listSecrets,
  openExternalUrl,
  saveSecret,
  testTranslateConnection,
  triggerCapture,
} from "@/lib/tauri";
import {
  DEFAULT_SETTINGS,
  type AppSettings,
  type ModelDownloadProgress,
  type OcrModelInfo,
  type UpdateCheckResult,
  type UpdateDownloadProgress,
  type WeChatOcrDownloadProgress,
  type WeChatOcrStatus,
} from "@/types";

type NavPane = "general" | "shortcuts" | "ocr" | "translate" | "about";

const LLM_PRESETS: Array<{
  id: AppSettings["llmPreset"];
  label: string;
  brand: BrandKey;
  url: string;
  model: string;
}> = [
  { id: "deepseek", label: "DeepSeek", brand: "deepseek", url: "https://api.deepseek.com/v1", model: "deepseek-chat" },
  { id: "openai", label: "OpenAI", brand: "openai", url: "https://api.openai.com/v1", model: "gpt-4o-mini" },
  { id: "gemini", label: "Gemini", brand: "gemini", url: "https://generativelanguage.googleapis.com/v1beta/openai", model: "gemini-2.5-flash" },
  { id: "qwen", label: "Qwen", brand: "qwen", url: "https://dashscope.aliyuncs.com/compatible-mode/v1", model: "qwen-plus" },
  { id: "ollama", label: "Ollama (Local)", brand: "ollama", url: "http://127.0.0.1:11434/v1", model: "qwen2.5:7b" },
];

function normalizeShortcutKey(e: KeyboardEvent): string | null {
  if (["Control", "Alt", "Shift", "Meta"].includes(e.key)) return null;
  if (e.code.startsWith("Key") && e.code.length === 4) {
    return e.code.slice(3).toUpperCase();
  }
  if (e.code.startsWith("Digit") && e.code.length === 6) {
    return e.code.slice(5);
  }
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(e.code)) {
    return e.code;
  }
  const codeMap: Record<string, string> = {
    Space: "Space",
    Tab: "Tab",
    Enter: "Enter",
    Backspace: "Backspace",
    Delete: "Delete",
    Insert: "Insert",
    Home: "Home",
    End: "End",
    PageUp: "PageUp",
    PageDown: "PageDown",
    ArrowUp: "Up",
    ArrowDown: "Down",
    ArrowLeft: "Left",
    ArrowRight: "Right",
    PrintScreen: "PrintScreen",
  };
  if (e.code in codeMap) return codeMap[e.code];
  if (e.key.length === 1 && e.key !== " ") return e.key.toUpperCase();
  return null;
}

const RELEASES_FALLBACK_URL = "https://github.com/Yuke08/PinTrans/releases";

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function formatPublishedDate(iso: string | null, locale: AppSettings["language"]): string | null {
  if (!iso) return null;
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return iso;
  return dt.toLocaleDateString(locale === "zh-CN" ? "zh-CN" : "en-US", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  });
}

export const SettingsPage: React.FC = () => {
  const { settings, shortcutErrors, patchSettings, setSettings } = useSettingsStore();
  const t = useCallback((k: string) => translate(settings.language, k), [settings.language]);

  const [activePane, setActivePane] = useState<NavPane>("general");
  const [appVersion, setAppVersion] = useState<string>("0.3.1");
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckResult | null>(null);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const [updateProgress, setUpdateProgress] = useState<UpdateDownloadProgress | null>(null);
  const [recordingKey, setRecordingKey] = useState<keyof AppSettings["shortcuts"] | null>(null);
  const [wechatStatus, setWechatStatus] = useState<WeChatOcrStatus | null>(null);
  const [wechatDownloading, setWechatDownloading] = useState(false);
  const [wechatDeleting, setWechatDeleting] = useState(false);
  const [wechatProgress, setWechatProgress] = useState<WeChatOcrDownloadProgress | null>(null);
  const [ocrModels, setOcrModels] = useState<OcrModelInfo[]>([]);
  const [modelMirror, setModelMirror] = useState<"hf-mirror" | "huggingface">("hf-mirror");
  const [downloadPct, setDownloadPct] = useState<Record<string, number>>({});
  const [configuredSecrets, setConfiguredSecrets] = useState<Set<string>>(new Set());
  const [secretDrafts, setSecretDrafts] = useState<Record<string, string>>({});
  const [testingConn, setTestingConn] = useState(false);
  const [testResult, setTestResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [toast, setToast] = useState<{ msg: string; tone: "neutral" | "success" | "error" } | null>(
    null
  );
  const toastTimer = useRef<number | null>(null);

  const flashToast = useCallback(
    (msg: string, tone: "neutral" | "success" | "error" = "neutral", durationMs?: number) => {
      setToast({ msg, tone });
      if (toastTimer.current) window.clearTimeout(toastTimer.current);
      const ms = durationMs ?? (tone === "error" ? 4200 : 2800);
      toastTimer.current = window.setTimeout(() => setToast(null), ms);
    },
    []
  );

  const refreshSecrets = useCallback(async () => {
    const keys = await listSecrets();
    setConfiguredSecrets(new Set(keys));
  }, []);

  const handleSaveSecretKey = async (keyName: string) => {
    const val = (secretDrafts[keyName] ?? "").trim();
    try {
      await saveSecret(keyName, val);
      setSecretDrafts((prev) => ({ ...prev, [keyName]: "" }));
      await refreshSecrets();
      flashToast(
        val
          ? settings.language === "zh-CN"
            ? "密钥已通过 Windows DPAPI 加密保存"
            : "Key encrypted & saved via Windows DPAPI"
          : settings.language === "zh-CN"
          ? "已清除密钥"
          : "Key cleared"
      );
    } catch (err) {
      flashToast(String(err));
    }
  };

  const handleTestTranslate = async () => {
    setTestingConn(true);
    setTestResult(null);
    try {
      await flushPendingSettingsPersist();
      const res = await testTranslateConnection();
      const msg = `✓ ${res.providerUsed} (${res.elapsedMs}ms): ${res.translated}`;
      setTestResult({ ok: true, text: msg });
      flashToast(msg, "success", 3600);
    } catch (err) {
      const raw = err instanceof Error ? err.message : String(err);
      const msg = raw.trim() || (settings.language === "zh-CN" ? "测试失败：请检查 API Key 与配置" : "Test failed: please check your API key and settings");
      setTestResult({ ok: false, text: msg });
      flashToast(msg, "error", 4500);
    } finally {
      setTestingConn(false);
    }
  };

  const refreshOcrMetadata = useCallback(async () => {
    const [wc, models] = await Promise.all([detectWeChatOcr(), listOcrModels()]);
    if (wc) setWechatStatus(wc);
    if (models.length > 0) setOcrModels(models);
  }, []);

  useEffect(() => {
    if (activePane === "ocr") {
      void refreshOcrMetadata();
    } else if (activePane === "translate") {
      void refreshSecrets();
    }
  }, [activePane, refreshOcrMetadata, refreshSecrets]);

  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlistenModel: (() => void) | undefined;
    let unlistenWechat: (() => void) | undefined;
    void listen<ModelDownloadProgress>("model:download-progress", (ev) => {
      const p = ev.payload;
      setDownloadPct((prev) => ({ ...prev, [p.modelId]: p.percent }));
      if (p.status === "done") {
        void refreshOcrMetadata();
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlistenModel = fn;
    });
    void listen<WeChatOcrDownloadProgress>("wechat-ocr:download-progress", (ev) => {
      const p = ev.payload;
      setWechatProgress(p);
      if (p.status === "done") {
        void refreshOcrMetadata();
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlistenWechat = fn;
    });
    return () => {
      disposed = true;
      unlistenModel?.();
      unlistenWechat?.();
    };
  }, [refreshOcrMetadata]);

  const handleDownloadWeChatRuntime = async () => {
    if (wechatDownloading || wechatDeleting) return;
    const mirror = modelMirror === "huggingface" ? "github" : "mirror";
    setWechatDownloading(true);
    setWechatProgress({
      percent: 0,
      currentFile: mirror === "github" ? "WeChatOCR.exe" : "WeChatOcr.nupkg (NuGet CDN)",
      fileIndex: 1,
      totalFiles: mirror === "github" ? 9 : 1,
      downloadedBytes: 0,
      totalBytes: mirror === "github" ? 60815689 : 141677472,
      status: "downloading",
      error: null,
    });
    try {
      const nextStatus = await downloadWeChatOcrRuntime(mirror);
      setWechatStatus(nextStatus);
      if (nextStatus.runnable) {
        await patchSettings({ ocrEngine: "wechat" });
        flashToast(
          settings.language === "zh-CN"
            ? "WeChatOCR 运行时已安装并自动启用"
            : "WeChatOCR runtime installed and enabled"
        );
      }
    } catch (err) {
      flashToast(
        settings.language === "zh-CN"
          ? `下载 WeChatOCR 运行时失败: ${String(err)}`
          : `WeChatOCR download failed: ${String(err)}`,
        "error",
        4500
      );
    } finally {
      setWechatDownloading(false);
      setWechatProgress(null);
    }
  };

  const handleDeleteWeChatRuntime = async () => {
    if (wechatDownloading || wechatDeleting) return;
    setWechatDeleting(true);
    try {
      const nextStatus = await deleteWeChatOcrRuntime();
      setWechatStatus(nextStatus);
      if (!nextStatus.runnable && settings.ocrEngine === "wechat") {
        await patchSettings({ ocrEngine: "paddle" });
      }
      flashToast(
        settings.language === "zh-CN" ? "已卸载 WeChatOCR 独立运行时" : "WeChatOCR runtime removed"
      );
    } catch (err) {
      flashToast(String(err), "error", 3500);
    } finally {
      setWechatDeleting(false);
    }
  };

  const handleDownloadModel = async (modelId: string) => {
    setDownloadPct((prev) => ({ ...prev, [modelId]: 1 }));
    try {
      const sha = await downloadOcrModel(modelId, modelMirror);
      flashToast(`SHA-256 ✓ ${sha.slice(0, 12)}...`);
      await refreshOcrMetadata();
    } catch (err) {
      flashToast(`Download failed: ${String(err)}`);
    } finally {
      setDownloadPct((prev) => {
        const next = { ...prev };
        delete next[modelId];
        return next;
      });
    }
  };

  const handleDeleteModel = async (modelId: string) => {
    await deleteOcrModel(modelId);
    await refreshOcrMetadata();
    flashToast(settings.language === "zh-CN" ? "已删除扩展模型" : "Model removed");
  };

  const handleOpenExternalUrl = useCallback(
    async (url: string) => {
      try {
        await openExternalUrl(url);
      } catch (err) {
        flashToast(String(err));
      }
    },
    [flashToast]
  );

  const handleCheckUpdate = useCallback(async () => {
    setCheckingUpdate(true);
    setUpdateError(null);
    try {
      const res = await checkForUpdate();
      setUpdateInfo(res);
      setAppVersion(res.currentVersion);
      if (res.hasUpdate) {
        flashToast(
          settings.language === "zh-CN"
            ? `发现新版本 v${res.latestVersion}`
            : `Update v${res.latestVersion} available`
        );
      } else {
        flashToast(
          settings.language === "zh-CN"
            ? `当前已是最新版本 (v${res.currentVersion})`
            : `Already up to date (v${res.currentVersion})`
        );
      }
    } catch (err) {
      setUpdateError(String(err));
    } finally {
      setCheckingUpdate(false);
    }
  }, [flashToast, settings.language]);

  const handleDownloadAndInstall = useCallback(async () => {
    if (!updateInfo?.downloadUrl || !updateInfo.assetName) return;
    setUpdateProgress({
      percent: 0,
      downloadedBytes: 0,
      totalBytes: updateInfo.assetSize ?? 0,
      status: "downloading",
      error: null,
    });
    try {
      await downloadAndInstallUpdate({
        downloadUrl: updateInfo.downloadUrl,
        assetName: updateInfo.assetName,
        expectedSize: updateInfo.assetSize,
      });
    } catch (err) {
      const msg = String(err);
      setUpdateProgress({
        percent: 0,
        downloadedBytes: 0,
        totalBytes: updateInfo.assetSize ?? 0,
        status: "error",
        error: msg,
      });
      flashToast(msg);
    }
  }, [updateInfo, flashToast]);

  useEffect(() => {
    let disposed = false;
    void Promise.all([getAppVersion(), getCachedUpdate()]).then(([ver, cached]) => {
      if (disposed) return;
      if (ver) setAppVersion(ver);
      if (cached) setUpdateInfo(cached);
    });
    return () => {
      disposed = true;
    };
  }, []);

  const updateBusyRef = useRef(false);
  updateBusyRef.current =
    checkingUpdate ||
    updateProgress?.status === "downloading" ||
    updateProgress?.status === "verifying" ||
    updateProgress?.status === "launching";

  const handleCheckUpdateRef = useRef(handleCheckUpdate);
  handleCheckUpdateRef.current = handleCheckUpdate;

  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    const unlisteners: Array<() => void> = [];

    void listen<UpdateCheckResult>("update:checked", (ev) => {
      setUpdateInfo(ev.payload);
      setAppVersion(ev.payload.currentVersion);
      setUpdateError(null);
    }).then((fn) => {
      if (disposed) fn();
      else unlisteners.push(fn);
    });

    void listen<UpdateDownloadProgress>("update:download-progress", (ev) => {
      setUpdateProgress(ev.payload);
    }).then((fn) => {
      if (disposed) fn();
      else unlisteners.push(fn);
    });

    void listen<{ pane?: NavPane; checkUpdate?: boolean }>("settings:navigate", (ev) => {
      if (ev.payload?.pane) {
        setActivePane(ev.payload.pane);
      }
      if (ev.payload?.checkUpdate && !updateBusyRef.current) {
        void handleCheckUpdateRef.current();
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlisteners.push(fn);
    });

    return () => {
      disposed = true;
      for (const fn of unlisteners) fn();
    };
  }, []);

  // Global keydown listener while recording a custom shortcut
  useEffect(() => {
    if (!recordingKey) return;
    const onKeyDown = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        setRecordingKey(null);
        return;
      }
      const key = normalizeShortcutKey(e);
      if (!key) return;
      const parts: string[] = [];
      if (e.ctrlKey) parts.push("Ctrl");
      if (e.altKey) parts.push("Alt");
      if (e.shiftKey) parts.push("Shift");
      parts.push(key);
      const combo = parts.join("+");
      void patchSettings({
        shortcuts: { ...settings.shortcuts, [recordingKey]: combo },
      });
      setRecordingKey(null);
      flashToast(`${combo}`);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [recordingKey, settings.shortcuts, patchSettings, flashToast]);

  const navItems: Array<{ id: NavPane; icon: IconName; label: string }> = [
    { id: "general", icon: "layoutGrid", label: t("navGeneral") },
    { id: "shortcuts", icon: "keyboard", label: t("navShortcuts") },
    { id: "ocr", icon: "textSelect", label: t("navOcr") },
    { id: "translate", icon: "languages", label: t("navTranslate") },
    { id: "about", icon: "info", label: t("navAbout") },
  ];

  const activeNavIdx = navItems.findIndex((i) => i.id === activePane);

  const onTitlebarMouseDown = (e: React.MouseEvent) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("button")) return;
    if (isTauri()) void getCurrentWindow().startDragging();
  };

  return (
    <div
      className="flex h-screen w-screen flex-col overflow-hidden"
      style={{ background: "var(--bg-mica)", color: "var(--fg-primary)" }}
    >
      {/* Custom Windows 11 Titlebar */}
      <header
        onMouseDown={onTitlebarMouseDown}
        className="flex h-10 shrink-0 items-center justify-between border-b pl-4"
        style={{ background: "var(--bg-sidebar)", borderColor: "var(--border-1)" }}
      >
        <div className="flex items-center gap-2.5 text-[12.5px] font-medium">
          <AppBrandMark size={18} />
          <span>{t("settingsTitle")}</span>
        </div>

        <div className="flex h-full items-center">
          <button
            onClick={() =>
              void triggerCapture("normal").catch((err) => flashToast(`Capture failed: ${String(err)}`))
            }
            className="mr-2 flex h-7 cursor-pointer items-center gap-1.5 rounded-[6px] border px-2.5 text-[11.5px] font-medium transition hover:bg-[var(--bg-subtle-hover)]"
            style={{
              background: "var(--accent-soft)",
              borderColor: "var(--accent-border)",
              color: "var(--accent)",
            }}
          >
            <Icon name="crop" size={13} />
            <span>{t("testCaptureBtn")}</span>
          </button>

          <button
            onClick={() => isTauri() && void getCurrentWindow().minimize()}
            className="flex h-full w-11 cursor-pointer items-center justify-center text-[var(--fg-secondary)] hover:bg-[var(--bg-subtle-hover)] hover:text-[var(--fg-primary)]"
          >
            <Icon name="minus" size={13} />
          </button>
          <button
            onClick={() => isTauri() && void getCurrentWindow().toggleMaximize()}
            className="flex h-full w-11 cursor-pointer items-center justify-center text-[var(--fg-secondary)] hover:bg-[var(--bg-subtle-hover)] hover:text-[var(--fg-primary)]"
          >
            <Icon name="square" size={12} />
          </button>
          <button
            onClick={() => isTauri() && void getCurrentWindow().close()}
            className="flex h-full w-11 cursor-pointer items-center justify-center text-[var(--fg-secondary)] hover:bg-[#D92B3A] hover:text-white"
          >
            <Icon name="x" size={13} />
          </button>
        </div>
      </header>

      {/* Main Split Shell */}
      <div className="grid min-h-0 flex-1 grid-cols-[230px_1fr]">
        {/* Left Navigation Rail */}
        <aside
          className="relative flex flex-col gap-0.5 border-r px-2.5 py-3"
          style={{ background: "var(--bg-sidebar)", borderColor: "var(--border-1)" }}
        >
          {/* Animated Fluent Vertical Accent Indicator */}
          <div
            style={{
              transform: `translateY(${activeNavIdx * 40}px)`,
              background: "var(--accent)",
              transition: "transform var(--dur-mid) var(--ease-fluent)",
            }}
            className="pointer-events-none absolute left-3 top-[22px] h-[18px] w-[3px] rounded-full"
          />

          {navItems.map((item) => {
            const active = item.id === activePane;
            return (
              <button
                key={item.id}
                onClick={() => setActivePane(item.id)}
                className={`flex h-[38px] cursor-pointer items-center gap-3 rounded-[6px] pl-3.5 pr-3 text-left text-[13px] transition ${
                  active
                    ? "bg-[var(--bg-subtle-hover)] font-semibold text-[var(--fg-primary)]"
                    : "font-medium text-[var(--fg-secondary)] hover:bg-[var(--bg-subtle-hover)] hover:text-[var(--fg-primary)]"
                }`}
              >
                <Icon
                  name={item.icon}
                  size={15}
                  className={active ? "text-[var(--accent)]" : ""}
                />
                <span className="flex-1 truncate">{item.label}</span>
                {item.id === "about" && updateInfo?.hasUpdate && (
                  <span
                    className="rounded-full px-1.5 py-0.5 text-[10px] font-semibold"
                    style={{
                      background: "var(--accent-soft)",
                      color: "var(--accent)",
                    }}
                  >
                    {t("updateNewBadge")}
                  </span>
                )}
              </button>
            );
          })}

          <div
            className="mt-auto flex flex-col gap-1 rounded-[8px] border px-3 py-2.5 text-[11.5px] text-[var(--fg-secondary)]"
            style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
          >
            <div className="flex items-center justify-between gap-1.5">
              <strong className="text-[var(--fg-primary)]">PinTrans</strong>
              <span className="mono text-[10.5px]">v{appVersion}</span>
            </div>
            {updateInfo?.hasUpdate ? (
              <button
                type="button"
                title={t("updateNavTooltip")}
                onClick={() => setActivePane("about")}
                className="mt-0.5 flex cursor-pointer items-center justify-between rounded-[6px] border px-2 py-1 text-[11px] font-medium transition hover:opacity-90"
                style={{
                  background: "var(--accent-soft)",
                  borderColor: "var(--accent-border)",
                  color: "var(--accent)",
                }}
              >
                <span className="mono">↑ v{updateInfo.latestVersion}</span>
                <Icon name="chevronRight" size={12} />
              </button>
            ) : (
              <span>{t("navFooter")}</span>
            )}
          </div>
        </aside>

        {/* Right Content Area */}
        <main className="min-h-0 overflow-y-auto px-7 py-6">
          <div className="flex flex-col gap-4">
          {activePane === "general" && (
            <>
              <div>
                <h2 className="m-0 text-[21px] font-semibold tracking-tight">{t("navGeneral")}</h2>
                <p className="mt-0.5 text-[12.5px] text-[var(--fg-secondary)]">{t("generalSub")}</p>
              </div>

              <SectionLabel>{t("secAppearance")}</SectionLabel>
              <div className="flex flex-col gap-1.5">
                <SettingRow
                  icon="contrast"
                  title={t("themeModeTitle")}
                  desc={t("themeModeDesc")}
                >
                  <div
                    className="inline-flex items-center gap-0.5 rounded-[8px] border p-0.5"
                    style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
                  >
                    {(["system", "light", "dark"] as const).map((mode) => (
                      <button
                        key={mode}
                        onClick={() => void patchSettings({ theme: mode })}
                        className={`cursor-pointer rounded-[6px] px-2.5 py-1 text-[12px] font-medium transition ${
                          settings.theme === mode
                            ? "bg-[var(--bg-card)] text-[var(--fg-primary)] shadow-sm"
                            : "text-[var(--fg-secondary)] hover:text-[var(--fg-primary)]"
                        }`}
                      >
                        {mode === "system"
                          ? t("themeSystem")
                          : mode === "light"
                          ? t("themeLight")
                          : t("themeDark")}
                      </button>
                    ))}
                  </div>
                </SettingRow>

                <SettingRow icon="globe" title={t("uiLangTitle")} desc={t("uiLangDesc")}>
                  <select
                    value={settings.language}
                    onChange={(e) =>
                      void patchSettings({ language: e.target.value as AppSettings["language"] })
                    }
                    className="h-8 rounded-[6px] border px-2.5 text-[12.5px]"
                    style={{
                      background: "var(--bg-input)",
                      borderColor: "var(--border-2)",
                      color: "var(--fg-primary)",
                    }}
                  >
                    <option value="zh-CN">简体中文 (zh-CN)</option>
                    <option value="en-US">English (en-US)</option>
                  </select>
                </SettingRow>
              </div>

              <SectionLabel>{t("secSystem")}</SectionLabel>
              <div className="flex flex-col gap-1.5">
                <SettingRow icon="zap" title={t("autoStartTitle")} desc={t("autoStartDesc")}>
                  <FluentToggle
                    checked={settings.autostart}
                    onChange={(v) => {
                      void patchSettings({ autostart: v })
                        .then(() =>
                          flashToast(
                            v
                              ? settings.language === "zh-CN"
                                ? "已开启开机自动启动（已写入当前用户启动项）"
                                : "Startup launch enabled (HKCU Run)"
                              : settings.language === "zh-CN"
                              ? "已关闭开机自动启动"
                              : "Startup launch disabled",
                            "success"
                          )
                        )
                        .catch((err) => {
                          const msg = err instanceof Error ? err.message : String(err);
                          flashToast(
                            settings.language === "zh-CN"
                              ? `开机自启设置失败：${msg}`
                              : `Autostart failed: ${msg}`,
                            "error",
                            4500
                          );
                        });
                    }}
                  />
                </SettingRow>
                <SettingRow icon="refreshCw" title={t("autoUpdateTitle")} desc={t("autoUpdateDesc")}>
                  <FluentToggle
                    checked={settings.autoCheckUpdate}
                    onChange={(v) => void patchSettings({ autoCheckUpdate: v })}
                  />
                </SettingRow>
                <SettingRow icon="appWindow" title={t("winDetectTitle")} desc={t("winDetectDesc")}>
                  <FluentToggle
                    checked={settings.smartWindowDetect}
                    onChange={(v) => void patchSettings({ smartWindowDetect: v })}
                  />
                </SettingRow>
                <SettingRow icon="search" title={t("magTitle")} desc={t("magDesc")}>
                  <FluentToggle
                    checked={settings.showMagnifier}
                    onChange={(v) => void patchSettings({ showMagnifier: v })}
                  />
                </SettingRow>
              </div>

              <div
                className="flex items-start gap-2.5 rounded-[8px] border px-3.5 py-2.5 text-[12px]"
                style={{
                  background: "var(--success-soft)",
                  borderColor: "var(--success-border)",
                }}
              >
                <Icon name="shieldCheck" size={15} className="mt-0.5 text-[var(--success)]" />
                <span>{t("privacyBanner")}</span>
              </div>
            </>
          )}

          {activePane === "shortcuts" && (
            <>
              <div className="flex items-center justify-between">
                <div>
                  <h2 className="m-0 text-[21px] font-semibold tracking-tight">
                    {t("navShortcuts")}
                  </h2>
                  <p className="mt-0.5 text-[12.5px] text-[var(--fg-secondary)]">
                    {t("shortcutsSub")}
                  </p>
                </div>
                <button
                  onClick={() => {
                    void patchSettings({ shortcuts: DEFAULT_SETTINGS.shortcuts });
                    flashToast(t("resetDefaults"));
                  }}
                  className="flex h-8 cursor-pointer items-center gap-1.5 rounded-[6px] border px-3 text-[12px] font-medium hover:bg-[var(--bg-subtle-hover)]"
                  style={{ background: "var(--bg-card)", borderColor: "var(--border-2)" }}
                >
                  <Icon name="rotateCcw" size={13} />
                  <span>{t("resetDefaults")}</span>
                </button>
              </div>

              <div className="flex flex-col gap-1.5">
                {(
                  [
                    ["capture", t("hkCapture"), t("hkCaptureDesc")],
                    ["captureTranslate", t("hkTranslate"), t("hkTranslateDesc")],
                    ["captureOcr", t("hkOcr"), t("hkOcrDesc")],
                  ] as const
                ).map(([key, title, desc]) => {
                  const errMsg = shortcutErrors[key];
                  return (
                    <div
                      key={key}
                      className="flex items-center justify-between gap-4 rounded-[8px] border px-4 py-3"
                      style={{ background: "var(--bg-card)", borderColor: "var(--border-1)" }}
                    >
                      <div>
                        <div className="flex items-center gap-2 text-[13.5px] font-medium">
                          <span>{title}</span>
                          {errMsg ? (
                            <StatusPill tone="amber">
                              {settings.language === "zh-CN" ? "热键冲突" : "Conflict"}
                            </StatusPill>
                          ) : (
                            <StatusPill tone="green">{t("registered")}</StatusPill>
                          )}
                        </div>
                        <div className="text-[12px] text-[var(--fg-secondary)]">
                          {errMsg ? errMsg : desc}
                        </div>
                      </div>
                      <button
                        onClick={() => setRecordingKey(key)}
                        className={`mono flex h-8 min-w-[104px] cursor-pointer items-center justify-center rounded-[6px] border border-b-2 px-3 text-[12px] font-semibold transition ${
                          recordingKey === key
                            ? "border-[var(--accent)] bg-[var(--accent-soft)] text-[var(--accent)]"
                            : "border-[var(--border-2)] bg-[var(--bg-input)] text-[var(--fg-primary)]"
                        }`}
                      >
                        {recordingKey === key ? t("pressKey") : settings.shortcuts[key]}
                      </button>
                    </div>
                  );
                })}

                <div
                  className="flex items-center justify-between gap-4 rounded-[8px] border px-4 py-3"
                  style={{ background: "var(--bg-card)", borderColor: "var(--border-1)" }}
                >
                  <div>
                    <div className="text-[13.5px] font-medium">{t("hkPinSwitch")}</div>
                    <div className="text-[12px] text-[var(--fg-secondary)]">{t("hkPinSwitchDesc")}</div>
                  </div>
                  <span className="mono rounded-[6px] border border-[var(--border-2)] bg-[var(--bg-input)] px-3 py-1 text-[12px] font-semibold">
                    Tab
                  </span>
                </div>

                <div
                  className="flex items-center justify-between gap-4 rounded-[8px] border px-4 py-3"
                  style={{ background: "var(--bg-card)", borderColor: "var(--border-1)" }}
                >
                  <div>
                    <div className="text-[13.5px] font-medium">{t("hkPinClose")}</div>
                    <div className="text-[12px] text-[var(--fg-secondary)]">{t("hkPinCloseDesc")}</div>
                  </div>
                  <span className="mono rounded-[6px] border border-[var(--border-2)] bg-[var(--bg-input)] px-3 py-1 text-[12px] font-semibold">
                    Esc
                  </span>
                </div>
              </div>
            </>
          )}

          {activePane === "ocr" && (
            <>
              <div>
                <h2 className="m-0 text-[21px] font-semibold tracking-tight">{t("navOcr")}</h2>
                <p className="mt-0.5 text-[12.5px] text-[var(--fg-secondary)]">{t("ocrSub")}</p>
              </div>

              <SectionLabel>{t("secOcrEngine")}</SectionLabel>
              <div className="flex flex-col gap-1.5">
                <div
                  onClick={() => void patchSettings({ ocrEngine: "paddle" })}
                  className="flex cursor-pointer items-center justify-between gap-4 rounded-[8px] border px-4 py-3 transition"
                  style={{
                    background: "var(--bg-card)",
                    borderColor:
                      settings.ocrEngine === "paddle" ? "var(--accent-border)" : "var(--border-1)",
                  }}
                >
                  <div className="flex items-center gap-3">
                    <div
                      className="flex h-8 w-8 items-center justify-center rounded-[7px] border"
                      style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
                    >
                      <BrandMark brand="paddle" />
                    </div>
                    <div>
                      <div className="flex items-center gap-2 text-[13.5px] font-medium">
                        <span>{t("paddleTitle")}</span>
                        <StatusPill tone="blue">{t("paddleBadge")}</StatusPill>
                      </div>
                      <div className="text-[12px] text-[var(--fg-secondary)]">{t("paddleDesc")}</div>
                    </div>
                  </div>
                  <StatusPill tone="green">
                    {settings.ocrEngine === "paddle"
                      ? settings.language === "zh-CN"
                        ? "使用中"
                        : "Active"
                      : settings.language === "zh-CN"
                      ? "已就绪"
                      : "Ready"}
                  </StatusPill>
                </div>

                <div
                  onClick={() => void patchSettings({ ocrEngine: "wechat" })}
                  className="shrink-0 overflow-hidden rounded-[8px] border transition"
                  style={{
                    background: "var(--bg-card)",
                    borderColor:
                      settings.ocrEngine === "wechat" ? "var(--accent-border)" : "var(--border-1)",
                  }}
                >
                  <div className="flex cursor-pointer items-center justify-between gap-4 px-4 py-3">
                    <div className="flex items-center gap-3">
                      <div
                        className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[7px] border"
                        style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
                      >
                        <BrandMark brand="wechat" />
                      </div>
                      <div>
                        <div className="flex flex-wrap items-center gap-2 text-[13.5px] font-medium">
                          <span>{t("wechatTitle")}</span>
                          {wechatStatus && (
                            <StatusPill tone={wechatStatus.runnable ? "green" : "amber"}>
                              {wechatStatus.runnable
                                ? settings.language === "zh-CN"
                                  ? `${wechatStatus.version ?? "WeChatOCR"} · 已就绪`
                                  : `${wechatStatus.version ?? "WeChatOCR"} · Ready`
                                : settings.language === "zh-CN"
                                ? "未安装运行时 (58 MB)"
                                : "Runtime Not Installed (58 MB)"}
                            </StatusPill>
                          )}
                          {settings.ocrEngine === "wechat" && (
                            <StatusPill tone={wechatStatus?.runnable ? "green" : "amber"}>
                              {wechatStatus?.runnable
                                ? settings.language === "zh-CN"
                                  ? "使用中"
                                  : "Active"
                                : settings.language === "zh-CN"
                                ? "已选（降级 PaddleOCR）"
                                : "Selected (Fallback)"}
                            </StatusPill>
                          )}
                        </div>
                        <div className="text-[12px] text-[var(--fg-secondary)]">{t("wechatDesc")}</div>
                      </div>
                    </div>
                    <div className="flex shrink-0 items-center gap-1.5">
                      {!wechatStatus?.runnable || wechatDownloading ? (
                        <button
                          disabled={wechatDownloading || wechatDeleting}
                          onClick={(e) => {
                            e.stopPropagation();
                            void handleDownloadWeChatRuntime();
                          }}
                          className="flex h-7 shrink-0 cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 text-[11.5px] font-medium transition hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-60"
                          style={{
                            background: "var(--accent-solid)",
                            color: "var(--accent-on-solid)",
                          }}
                        >
                          <Icon
                            name={wechatDownloading ? "refreshCw" : "download"}
                            size={12}
                            className={wechatDownloading ? "animate-spin" : ""}
                          />
                          <span>
                            {wechatDownloading
                              ? `${wechatProgress?.percent ?? 0}%`
                              : settings.language === "zh-CN"
                              ? "一键下载运行时"
                              : "Download Runtime"}
                          </span>
                        </button>
                      ) : (
                        wechatStatus.source === "standalone" && (
                          <button
                            disabled={wechatDeleting || wechatDownloading}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleDeleteWeChatRuntime();
                            }}
                            className="flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-[6px] border px-2.5 text-[11.5px] font-medium text-[var(--danger)] hover:bg-[var(--danger-soft)] disabled:cursor-not-allowed disabled:opacity-50"
                            style={{ background: "var(--bg-card)", borderColor: "var(--border-2)" }}
                          >
                            <Icon name="x" size={12} />
                            <span>{settings.language === "zh-CN" ? "卸载" : "Remove"}</span>
                          </button>
                        )
                      )}
                      <button
                        disabled={wechatDownloading || wechatDeleting}
                        onClick={(e) => {
                          e.stopPropagation();
                          void refreshOcrMetadata().then(() =>
                            flashToast(
                              settings.language === "zh-CN" ? "已刷新检测状态" : "Detection refreshed"
                            )
                          );
                        }}
                        className="flex h-7 shrink-0 cursor-pointer items-center gap-1.5 rounded-[6px] border px-2.5 text-[11.5px] font-medium hover:bg-[var(--bg-subtle-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                        style={{ background: "var(--bg-card)", borderColor: "var(--border-2)" }}
                      >
                        <Icon name="refreshCw" size={12} />
                        <span>{settings.language === "zh-CN" ? "重新探测" : "Re-detect"}</span>
                      </button>
                    </div>
                  </div>
                  {wechatDownloading && wechatProgress && (
                    <div
                      className="border-t px-4 py-2.5"
                      style={{ background: "var(--bg-card-nested)", borderColor: "var(--border-1)" }}
                    >
                      <div className="mb-1.5 flex items-center justify-between text-[11.5px] text-[var(--fg-secondary)]">
                        <span className="mono truncate">
                          {wechatProgress.status === "verifying"
                            ? settings.language === "zh-CN"
                              ? "正在校验并解压 x64 运行时..."
                              : "Verifying & extracting x64 runtime..."
                            : wechatProgress.totalFiles <= 1
                            ? settings.language === "zh-CN"
                              ? `正在下载：${wechatProgress.currentFile}`
                              : `Downloading: ${wechatProgress.currentFile}`
                            : settings.language === "zh-CN"
                            ? `正在下载 (${wechatProgress.fileIndex}/${wechatProgress.totalFiles})：${wechatProgress.currentFile}`
                            : `Downloading (${wechatProgress.fileIndex}/${wechatProgress.totalFiles}): ${wechatProgress.currentFile}`}
                        </span>
                        <span className="mono shrink-0 font-medium text-[var(--accent)]">
                          {wechatProgress.percent}% · {formatBytes(wechatProgress.downloadedBytes)} /{" "}
                          {formatBytes(wechatProgress.totalBytes)}
                        </span>
                      </div>
                      <div
                        className="h-1.5 w-full overflow-hidden rounded-full"
                        style={{ background: "var(--bg-subtle-active)" }}
                      >
                        <div
                          className="h-full rounded-full transition-all duration-150"
                          style={{
                            width: `${Math.max(2, wechatProgress.percent)}%`,
                            background: "var(--accent-solid)",
                          }}
                        />
                      </div>
                    </div>
                  )}
                  {wechatStatus && (
                    <div
                      className="mono border-t px-4 py-2 text-[11px] text-[var(--fg-secondary)]"
                      style={{ background: "var(--bg-card-nested)", borderColor: "var(--border-1)" }}
                    >
                      {wechatStatus.ocrPath ? `${wechatStatus.ocrPath} · ` : ""}
                      {wechatStatus.note}
                    </div>
                  )}
                </div>
              </div>

              <div className="flex items-center justify-between pt-1">
                <SectionLabel>{t("secModels")}</SectionLabel>
                <select
                  value={modelMirror}
                  onChange={(e) => setModelMirror(e.target.value as "hf-mirror" | "huggingface")}
                  className="h-7 rounded-[6px] border px-2 text-[11.5px]"
                  style={{
                    background: "var(--bg-input)",
                    borderColor: "var(--border-2)",
                    color: "var(--fg-primary)",
                  }}
                >
                  <option value="hf-mirror">国内加速镜像 (hf-mirror)</option>
                  <option value="huggingface">HuggingFace 官方源</option>
                </select>
              </div>
              <div className="flex flex-col gap-1.5">
                {(ocrModels.length > 0
                  ? ocrModels
                  : [
                      {
                        id: "ch",
                        name: "中英通用模型 (ch_PP-OCRv4 Mobile)",
                        filename: "ch_PP-OCRv4_rec_infer.onnx",
                        sizeLabel: "14.9 MB (Det + Rec)",
                        builtIn: true,
                        installed: true,
                        sha256: null,
                      },
                      {
                        id: "ja",
                        name: "日语识别模型 (japan_PP-OCRv3)",
                        filename: "japan_PP-OCRv3_rec_infer.onnx",
                        sizeLabel: "8.6 MB",
                        builtIn: false,
                        installed: false,
                        sha256: null,
                      },
                      {
                        id: "ko",
                        name: "韩语识别模型 (korean_PP-OCRv3)",
                        filename: "korean_PP-OCRv3_rec_infer.onnx",
                        sizeLabel: "7.9 MB",
                        builtIn: false,
                        installed: false,
                        sha256: null,
                      },
                    ]
                ).map((m) => {
                  const pct = downloadPct[m.id];
                  return (
                    <div
                      key={m.id}
                      className="flex items-center justify-between gap-4 rounded-[8px] border px-4 py-3"
                      style={{ background: "var(--bg-card)", borderColor: "var(--border-1)" }}
                    >
                      <div>
                        <div className="flex items-center gap-2 text-[13px] font-medium">
                          <span>{m.name}</span>
                          <span className="mono text-[11px] text-[var(--fg-secondary)]">
                            {m.sizeLabel}
                          </span>
                        </div>
                        <div className="mono text-[11px] text-[var(--fg-secondary)]">
                          {m.builtIn
                            ? "Bundled offline · resources/models"
                            : "%APPDATA%\\PinTrans\\models\\"}
                        </div>
                      </div>
                      {m.builtIn ? (
                        <StatusPill tone="green">
                          {m.installed
                            ? settings.language === "zh-CN"
                              ? "已内置"
                              : "Built-in"
                            : "Missing"}
                        </StatusPill>
                      ) : pct !== undefined ? (
                        <div className="flex items-center gap-2">
                          <div className="h-1.5 w-24 overflow-hidden rounded-full bg-[var(--bg-subtle)]">
                            <div
                              style={{ width: `${pct}%`, background: "var(--accent-solid)" }}
                              className="h-full transition-all"
                            />
                          </div>
                          <span className="mono w-8 text-right text-[11px]">{pct}%</span>
                        </div>
                      ) : m.installed ? (
                        <div className="flex items-center gap-2">
                          <StatusPill tone="green">
                            {settings.language === "zh-CN" ? "已就绪" : "Ready"}
                          </StatusPill>
                          <button
                            onClick={() => void handleDeleteModel(m.id)}
                            className="cursor-pointer rounded-[6px] border px-2 py-1 text-[11px] text-[var(--danger)] hover:bg-[var(--danger-soft)]"
                            style={{ borderColor: "var(--border-2)" }}
                          >
                            {settings.language === "zh-CN" ? "删除" : "Delete"}
                          </button>
                        </div>
                      ) : (
                        <button
                          onClick={() => void handleDownloadModel(m.id)}
                          className="flex h-7 cursor-pointer items-center gap-1.5 rounded-[6px] px-2.5 text-[11.5px] font-semibold transition"
                          style={{
                            background: "var(--accent-solid)",
                            color: "var(--accent-on-solid)",
                          }}
                        >
                          <Icon name="download" size={12} />
                          <span>{settings.language === "zh-CN" ? "下载模型" : "Download"}</span>
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>
            </>
          )}

          {activePane === "translate" && (
            <>
              <div className="flex items-center justify-between gap-3">
                <div>
                  <h2 className="m-0 text-[21px] font-semibold tracking-tight">{t("navTranslate")}</h2>
                  <p className="mt-0.5 text-[12.5px] text-[var(--fg-secondary)]">{t("transSub")}</p>
                </div>
                <button
                  disabled={testingConn}
                  onClick={() => void handleTestTranslate()}
                  className="flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-[6px] border px-3 text-[12px] font-medium transition hover:bg-[var(--bg-subtle-hover)] disabled:opacity-50"
                  style={{ background: "var(--bg-card)", borderColor: "var(--border-2)" }}
                >
                  <Icon name={testingConn ? "refreshCw" : "activity"} size={13} className={testingConn ? "animate-spin" : ""} />
                  <span>
                    {testingConn
                      ? settings.language === "zh-CN"
                        ? "测试中..."
                        : "Testing..."
                      : settings.language === "zh-CN"
                      ? "测试当前通道"
                      : "Test Provider"}
                  </span>
                </button>
              </div>

              {testResult && (
                <div
                  className="flex items-center justify-between gap-2.5 rounded-[8px] border px-3.5 py-2.5 text-[12px]"
                  style={
                    testResult.ok
                      ? {
                          background: "var(--success-soft)",
                          borderColor: "var(--success-border)",
                          color: "var(--success)",
                        }
                      : {
                          background: "var(--danger-soft)",
                          borderColor: "var(--danger)",
                          color: "var(--danger)",
                        }
                  }
                >
                  <span className="min-w-0 flex-1 break-words font-medium">{testResult.text}</span>
                  <button
                    type="button"
                    onClick={() => setTestResult(null)}
                    className="cursor-pointer rounded p-0.5 opacity-75 hover:opacity-100"
                  >
                    <Icon name="x" size={13} />
                  </button>
                </div>
              )}

              <SettingRow icon="compare" title={t("autoLangTitle")} desc={t("autoLangDesc")}>
                <StatusPill tone="blue">Auto ↔ zh-CN / en</StatusPill>
              </SettingRow>

              <SectionLabel>{t("secTransProviders")}</SectionLabel>
              <div className="flex flex-col gap-1.5">
                <div
                  onClick={() => {
                    setTestResult(null);
                    void patchSettings({ translateProvider: "free" });
                  }}
                  className="flex cursor-pointer items-center justify-between gap-4 rounded-[8px] border px-4 py-3"
                  style={{
                    background: "var(--bg-card)",
                    borderColor:
                      settings.translateProvider === "free"
                        ? "var(--accent-border)"
                        : "var(--border-1)",
                  }}
                >
                  <div className="flex items-center gap-3">
                    <div
                      className="flex h-8 w-8 items-center justify-center rounded-[7px] border"
                      style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
                    >
                      <BrandMark brand="edge" />
                    </div>
                    <div>
                      <div className="text-[13.5px] font-medium">{t("freeChanTitle")}</div>
                      <div className="text-[12px] text-[var(--fg-secondary)]">{t("freeChanDesc")}</div>
                    </div>
                  </div>
                  <StatusPill tone="green">
                    {settings.translateProvider === "free"
                      ? settings.language === "zh-CN"
                        ? "使用中 · 免 Key"
                        : "Active · Free"
                      : settings.language === "zh-CN"
                      ? "免 Key"
                      : "Free"}
                  </StatusPill>
                </div>

                {/* OpenAI-Compatible LLM Expander with Real DPAPI Key Storage */}
                <div
                  onClick={() => {
                    setTestResult(null);
                    void patchSettings({ translateProvider: "llm" });
                  }}
                  className="shrink-0 overflow-hidden rounded-[8px] border"
                  style={{
                    background: "var(--bg-card)",
                    borderColor:
                      settings.translateProvider === "llm"
                        ? "var(--accent-border)"
                        : "var(--border-1)",
                  }}
                >
                  <div className="flex cursor-pointer items-center justify-between gap-4 px-4 py-3">
                    <div className="flex items-center gap-3">
                      <div
                        className="flex h-8 w-8 items-center justify-center rounded-[7px] border"
                        style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
                      >
                        <BrandMark brand={settings.llmPreset} />
                      </div>
                      <div>
                        <div className="flex items-center gap-2 text-[13.5px] font-medium">
                          <span>{t("llmTitle")}</span>
                          <StatusPill tone="blue">DPAPI</StatusPill>
                        </div>
                        <div className="text-[12px] text-[var(--fg-secondary)]">{t("llmDesc")}</div>
                      </div>
                    </div>
                    {settings.translateProvider === "llm" && (
                      <StatusPill tone="green">
                        {settings.language === "zh-CN" ? "使用中" : "Active"}
                      </StatusPill>
                    )}
                  </div>

                  <div
                    className="flex flex-col gap-3 border-t px-4 py-3"
                    style={{ background: "var(--bg-card-nested)", borderColor: "var(--border-1)" }}
                    onClick={(e) => e.stopPropagation()}
                  >
                    <div className="flex flex-wrap gap-1.5">
                      {LLM_PRESETS.map((p) => (
                        <button
                          key={p.id}
                          onClick={() =>
                            void patchSettings({
                              translateProvider: "llm",
                              llmPreset: p.id,
                              llmBaseUrl: p.url,
                              llmModel: p.model,
                            })
                          }
                          className={`flex h-7 cursor-pointer items-center gap-1.5 rounded-full border px-2.5 text-[12px] font-medium transition ${
                            settings.llmPreset === p.id
                              ? "border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                              : "border-[var(--border-1)] bg-[var(--bg-card)] text-[var(--fg-secondary)] hover:text-[var(--fg-primary)]"
                          }`}
                        >
                          <BrandMark brand={p.brand} size={14} />
                          <span>{p.label}</span>
                        </button>
                      ))}
                    </div>

                    <div className="grid grid-cols-2 gap-2.5">
                      <label className="flex flex-col gap-1 text-[11.5px] text-[var(--fg-secondary)]">
                        Base URL
                        <input
                          value={settings.llmBaseUrl}
                          onChange={(e) => void patchSettings({ llmBaseUrl: e.target.value })}
                          className="mono h-8 rounded-[6px] border px-2.5 text-[12px] text-[var(--fg-primary)]"
                          style={{ background: "var(--bg-input)", borderColor: "var(--border-2)" }}
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-[11.5px] text-[var(--fg-secondary)]">
                        Model
                        <input
                          value={settings.llmModel}
                          onChange={(e) => void patchSettings({ llmModel: e.target.value })}
                          className="mono h-8 rounded-[6px] border px-2.5 text-[12px] text-[var(--fg-primary)]"
                          style={{ background: "var(--bg-input)", borderColor: "var(--border-2)" }}
                        />
                      </label>
                    </div>

                    <SecretField
                      label="API Key"
                      keyName="llm_api_key"
                      configured={configuredSecrets.has("llm_api_key")}
                      value={secretDrafts["llm_api_key"] ?? ""}
                      onChange={(v) => setSecretDrafts((prev) => ({ ...prev, llm_api_key: v }))}
                      onSave={() => void handleSaveSecretKey("llm_api_key")}
                      zh={settings.language === "zh-CN"}
                    />

                    <label className="flex flex-col gap-1 text-[11.5px] text-[var(--fg-secondary)]">
                      <span>{settings.language === "zh-CN" ? "自定义翻译 Prompt（留空使用内置精简指令）" : "Custom System Prompt (optional)"}</span>
                      <input
                        value={settings.llmSystemPrompt}
                        onChange={(e) => void patchSettings({ llmSystemPrompt: e.target.value })}
                        placeholder={settings.language === "zh-CN" ? "例如：保留专业术语与代码标识符，译文尽量简短以适配原图位置" : "e.g. Keep technical terms concise to fit original UI boxes"}
                        className="h-8 rounded-[6px] border px-2.5 text-[12px] text-[var(--fg-primary)]"
                        style={{ background: "var(--bg-input)", borderColor: "var(--border-2)" }}
                      />
                    </label>
                  </div>
                </div>

                {/* Traditional APIs with Real DPAPI Credential Inputs */}
                <div
                  onClick={() => {
                    setTestResult(null);
                    void patchSettings({ translateProvider: "classic" });
                  }}
                  className="shrink-0 overflow-hidden rounded-[8px] border"
                  style={{
                    background: "var(--bg-card)",
                    borderColor:
                      settings.translateProvider === "classic"
                        ? "var(--accent-border)"
                        : "var(--border-1)",
                  }}
                >
                  <div className="flex cursor-pointer items-center justify-between gap-4 px-4 py-3">
                    <div className="flex items-center gap-3">
                      <div
                        className="flex h-8 w-8 items-center justify-center rounded-[7px] border"
                        style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
                      >
                        <BrandMark brand="deepl" />
                      </div>
                      <div>
                        <div className="text-[13.5px] font-medium">{t("classicTitle")}</div>
                        <div className="text-[12px] text-[var(--fg-secondary)]">{t("classicDesc")}</div>
                      </div>
                    </div>
                    <select
                      value={settings.classicProvider}
                      onClick={(e) => e.stopPropagation()}
                      onChange={(e) =>
                        void patchSettings({
                          translateProvider: "classic",
                          classicProvider: e.target.value as AppSettings["classicProvider"],
                        })
                      }
                      className="h-8 rounded-[6px] border px-2.5 text-[12px]"
                      style={{
                        background: "var(--bg-input)",
                        borderColor: "var(--border-2)",
                        color: "var(--fg-primary)",
                      }}
                    >
                      <option value="deepl">DeepL API</option>
                      <option value="tencent">腾讯翻译君</option>
                      <option value="baidu">百度翻译</option>
                      <option value="youdao">有道智云</option>
                    </select>
                  </div>

                  {settings.translateProvider === "classic" && (
                    <div
                      className="flex flex-col gap-2.5 border-t px-4 py-3"
                      style={{ background: "var(--bg-card-nested)", borderColor: "var(--border-1)" }}
                      onClick={(e) => e.stopPropagation()}
                    >
                      {settings.classicProvider === "deepl" && (
                        <SecretField
                          label="DeepL Auth Key"
                          keyName="deepl_api_key"
                          configured={configuredSecrets.has("deepl_api_key")}
                          value={secretDrafts["deepl_api_key"] ?? ""}
                          onChange={(v) => setSecretDrafts((p) => ({ ...p, deepl_api_key: v }))}
                          onSave={() => void handleSaveSecretKey("deepl_api_key")}
                          zh={settings.language === "zh-CN"}
                        />
                      )}
                      {settings.classicProvider === "tencent" && (
                        <>
                          <SecretField
                            label="SecretId"
                            keyName="tencent_secret_id"
                            configured={configuredSecrets.has("tencent_secret_id")}
                            value={secretDrafts["tencent_secret_id"] ?? ""}
                            onChange={(v) => setSecretDrafts((p) => ({ ...p, tencent_secret_id: v }))}
                            onSave={() => void handleSaveSecretKey("tencent_secret_id")}
                            zh={settings.language === "zh-CN"}
                          />
                          <SecretField
                            label="SecretKey"
                            keyName="tencent_secret_key"
                            configured={configuredSecrets.has("tencent_secret_key")}
                            value={secretDrafts["tencent_secret_key"] ?? ""}
                            onChange={(v) => setSecretDrafts((p) => ({ ...p, tencent_secret_key: v }))}
                            onSave={() => void handleSaveSecretKey("tencent_secret_key")}
                            zh={settings.language === "zh-CN"}
                          />
                        </>
                      )}
                      {settings.classicProvider === "baidu" && (
                        <>
                          <SecretField
                            label="App ID"
                            keyName="baidu_app_id"
                            configured={configuredSecrets.has("baidu_app_id")}
                            value={secretDrafts["baidu_app_id"] ?? ""}
                            onChange={(v) => setSecretDrafts((p) => ({ ...p, baidu_app_id: v }))}
                            onSave={() => void handleSaveSecretKey("baidu_app_id")}
                            zh={settings.language === "zh-CN"}
                          />
                          <SecretField
                            label="Secret Key"
                            keyName="baidu_secret_key"
                            configured={configuredSecrets.has("baidu_secret_key")}
                            value={secretDrafts["baidu_secret_key"] ?? ""}
                            onChange={(v) => setSecretDrafts((p) => ({ ...p, baidu_secret_key: v }))}
                            onSave={() => void handleSaveSecretKey("baidu_secret_key")}
                            zh={settings.language === "zh-CN"}
                          />
                        </>
                      )}
                      {settings.classicProvider === "youdao" && (
                        <>
                          <SecretField
                            label="App Key"
                            keyName="youdao_app_key"
                            configured={configuredSecrets.has("youdao_app_key")}
                            value={secretDrafts["youdao_app_key"] ?? ""}
                            onChange={(v) => setSecretDrafts((p) => ({ ...p, youdao_app_key: v }))}
                            onSave={() => void handleSaveSecretKey("youdao_app_key")}
                            zh={settings.language === "zh-CN"}
                          />
                          <SecretField
                            label="App Secret"
                            keyName="youdao_app_secret"
                            configured={configuredSecrets.has("youdao_app_secret")}
                            value={secretDrafts["youdao_app_secret"] ?? ""}
                            onChange={(v) => setSecretDrafts((p) => ({ ...p, youdao_app_secret: v }))}
                            onSave={() => void handleSaveSecretKey("youdao_app_secret")}
                            zh={settings.language === "zh-CN"}
                          />
                        </>
                      )}
                    </div>
                  )}
                </div>
              </div>
            </>
          )}

          {activePane === "about" && (
            <>
              <h2 className="m-0 text-[21px] font-semibold tracking-tight">{t("navAbout")}</h2>
              <div
                className="flex flex-col gap-3 rounded-[10px] border p-5"
                style={{ background: "var(--bg-card)", borderColor: "var(--border-1)" }}
              >
                <div className="flex items-center gap-3.5">
                  <AppBrandMark size={44} />
                  <div>
                    <div className="flex items-center gap-2 text-[18px] font-bold">
                      <span>PinTrans</span>
                      <StatusPill tone="blue">v{appVersion}</StatusPill>
                      <StatusPill tone="green">MIT License</StatusPill>
                    </div>
                    <div className="mt-0.5 text-[12.5px] text-[var(--fg-secondary)]">
                      {t("aboutSubtitle")}
                    </div>
                  </div>
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {["Tauri v2", "Rust + windows-rs", "React 19", "Tailwind v4", "Fluent 2"].map(
                    (tag) => (
                      <span
                        key={tag}
                        className="rounded-full border px-2.5 py-0.5 text-[11.5px] text-[var(--fg-secondary)]"
                        style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
                      >
                        {tag}
                      </span>
                    )
                  )}
                </div>
              </div>

              {/* Online Update Check & Release Notes Card */}
              <div
                className="shrink-0 overflow-hidden rounded-[10px] border"
                style={{
                  background: "var(--bg-card)",
                  borderColor: updateInfo?.hasUpdate ? "var(--accent-border)" : "var(--border-1)",
                }}
              >
                <div className="flex items-center justify-between gap-4 px-4 py-3.5">
                  <div className="flex min-w-0 items-center gap-3">
                    <div
                      className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[7px] border text-[var(--accent)]"
                      style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
                    >
                      <Icon name="download" size={15} />
                    </div>
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-2 text-[13.5px] font-medium">
                        <span>{t("updateSectionTitle")}</span>
                        {checkingUpdate ? (
                          <StatusPill tone="blue">{t("updateCheckingBtn")}</StatusPill>
                        ) : updateError ? (
                          <StatusPill tone="amber">
                            {updateError.includes("暂未发现可用") || updateError.includes("尚未公开发布")
                              ? t("updateStatusNoRelease")
                              : t("updateStatusError")}
                          </StatusPill>
                        ) : updateInfo?.hasUpdate ? (
                          <StatusPill tone="blue">
                            {t("updateStatusAvailable")} · v{updateInfo.latestVersion}
                          </StatusPill>
                        ) : updateInfo ? (
                          <StatusPill tone="green">{t("updateStatusUpToDate")}</StatusPill>
                        ) : null}
                      </div>
                      <div className="text-[12px] text-[var(--fg-secondary)]">
                        {t("updateSectionDesc")}
                      </div>
                    </div>
                  </div>

                  <button
                    type="button"
                    disabled={
                      checkingUpdate ||
                      updateProgress?.status === "downloading" ||
                      updateProgress?.status === "verifying" ||
                      updateProgress?.status === "launching"
                    }
                    onClick={() => void handleCheckUpdate()}
                    className="flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-[6px] border px-3 text-[12px] font-medium transition hover:bg-[var(--bg-subtle-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                    style={{ background: "var(--bg-card)", borderColor: "var(--border-2)" }}
                  >
                    <Icon
                      name="refreshCw"
                      size={13}
                      className={checkingUpdate ? "animate-spin" : ""}
                    />
                    <span>{checkingUpdate ? t("updateCheckingBtn") : t("updateCheckBtn")}</span>
                  </button>
                </div>

                {(updateError || updateInfo) && (
                  <div
                    className="flex flex-col gap-3 border-t px-4 py-3.5"
                    style={{ background: "var(--bg-card-nested)", borderColor: "var(--border-1)" }}
                  >
                    {updateError && (
                      <div
                        className="flex flex-wrap items-center justify-between gap-2.5 rounded-[8px] border px-3 py-2.5 text-[12px]"
                        style={{
                          background: "var(--warning-soft)",
                          borderColor: "var(--warning-border)",
                          color: "var(--warning)",
                        }}
                      >
                        <span className="min-w-0 flex-1 break-words">{updateError}</span>
                        <button
                          type="button"
                          onClick={() => void handleOpenExternalUrl(RELEASES_FALLBACK_URL)}
                          className="flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-[6px] border px-2.5 text-[11.5px] font-medium hover:opacity-85"
                          style={{
                            background: "var(--bg-card)",
                            borderColor: "var(--border-2)",
                            color: "var(--fg-primary)",
                          }}
                        >
                          <Icon name="externalLink" size={12} />
                          <span>{t("updateOpenReleasesFallback")}</span>
                        </button>
                      </div>
                    )}

                    {updateInfo && (
                      <>
                        {/* Version & Release Metadata Strip */}
                        <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[12px]">
                          <div className="flex items-center gap-1.5">
                            <span className="text-[var(--fg-secondary)]">
                              {t("updateCurrentVersion")}:
                            </span>
                            <span className="mono font-semibold text-[var(--fg-primary)]">
                              v{updateInfo.currentVersion}
                            </span>
                            <span className="text-[var(--fg-tertiary)]">→</span>
                            <span className="text-[var(--fg-secondary)]">
                              {t("updateLatestVersion")}:
                            </span>
                            <span
                              className="mono font-semibold"
                              style={{
                                color: updateInfo.hasUpdate
                                  ? "var(--accent)"
                                  : "var(--success)",
                              }}
                            >
                              v{updateInfo.latestVersion}
                            </span>
                          </div>

                          {formatPublishedDate(updateInfo.publishedAt, settings.language) && (
                            <div className="flex items-center gap-1 text-[var(--fg-secondary)]">
                              <span>{t("updatePublishedAt")}:</span>
                              <span className="mono">
                                {formatPublishedDate(updateInfo.publishedAt, settings.language)}
                              </span>
                            </div>
                          )}

                          {updateInfo.assetName && (
                            <div className="flex items-center gap-1 text-[var(--fg-secondary)]">
                              <span>{t("updateInstallerLabel")}:</span>
                              <span className="mono">
                                {updateInfo.assetName}
                                {updateInfo.assetSize
                                  ? ` (${formatBytes(updateInfo.assetSize)})`
                                  : ""}
                              </span>
                            </div>
                          )}
                        </div>

                        {/* Release Notes Box */}
                        <div className="flex flex-col gap-1.5">
                          <div className="flex items-center justify-between text-[11.5px] font-semibold text-[var(--fg-secondary)]">
                            <span>
                              {t("updateNotesTitle")} · {updateInfo.releaseName}
                            </span>
                            <span className="mono font-normal text-[var(--fg-tertiary)]">
                              {updateInfo.tagName}
                            </span>
                          </div>
                          <div
                            className="max-h-52 overflow-y-auto rounded-[8px] border px-3.5 py-2.5"
                            style={{ background: "var(--bg-card)", borderColor: "var(--border-1)" }}
                          >
                            <ReleaseNotesView
                              content={updateInfo.releaseNotes}
                              emptyText={t("updateNoNotes")}
                              onOpenUrl={(url) => void handleOpenExternalUrl(url)}
                            />
                          </div>
                        </div>

                        {/* Download Progress or Action Buttons */}
                        {updateProgress &&
                        (updateProgress.status === "downloading" ||
                          updateProgress.status === "verifying" ||
                          updateProgress.status === "launching") ? (
                          <div className="flex flex-col gap-1.5 pt-0.5">
                            <div className="flex items-center justify-between text-[11.5px]">
                              <span className="font-medium text-[var(--accent)]">
                                {updateProgress.status === "downloading"
                                  ? t("updateDownloadingStatus")
                                  : updateProgress.status === "verifying"
                                  ? t("updateVerifyingStatus")
                                  : t("updateLaunchingStatus")}
                              </span>
                              <span className="mono text-[var(--fg-secondary)]">
                                {updateProgress.totalBytes > 0
                                  ? `${formatBytes(updateProgress.downloadedBytes)} / ${formatBytes(
                                      updateProgress.totalBytes
                                    )} (${updateProgress.percent}%)`
                                  : `${updateProgress.percent}%`}
                              </span>
                            </div>
                            <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--bg-subtle)]">
                              <div
                                style={{
                                  width: `${Math.max(updateProgress.percent, 3)}%`,
                                  background: "var(--accent-solid)",
                                }}
                                className="h-full transition-all"
                              />
                            </div>
                          </div>
                        ) : (
                          <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                            <div className="flex flex-wrap items-center gap-2">
                              {updateInfo.hasUpdate &&
                              updateInfo.downloadUrl &&
                              updateInfo.assetName ? (
                                <button
                                  type="button"
                                  onClick={() => void handleDownloadAndInstall()}
                                  className="flex h-8 cursor-pointer items-center gap-1.5 rounded-[6px] px-3.5 text-[12px] font-semibold transition hover:opacity-92"
                                  style={{
                                    background: "var(--accent-solid)",
                                    color: "var(--accent-on-solid)",
                                  }}
                                >
                                  <Icon name="download" size={13} />
                                  <span>
                                    {updateProgress?.status === "error"
                                      ? t("updateRetryBtn")
                                      : `${t("updateDownloadInstallBtn")} v${updateInfo.latestVersion}`}
                                  </span>
                                </button>
                              ) : updateInfo.hasUpdate ? (
                                <span className="text-[11.5px] text-[var(--fg-secondary)]">
                                  {t("updateNoAssetHint")}
                                </span>
                              ) : null}

                              <button
                                type="button"
                                onClick={() =>
                                  void handleOpenExternalUrl(
                                    updateInfo.releaseUrl || RELEASES_FALLBACK_URL
                                  )
                                }
                                className="flex h-8 cursor-pointer items-center gap-1.5 rounded-[6px] border px-3 text-[12px] font-medium transition hover:bg-[var(--bg-subtle-hover)]"
                                style={{
                                  background: "var(--bg-card)",
                                  borderColor: "var(--border-2)",
                                  color: "var(--fg-primary)",
                                }}
                              >
                                <Icon name="externalLink" size={12} />
                                <span>{t("updateOpenReleaseBtn")}</span>
                              </button>
                            </div>

                            {updateProgress?.status === "error" && updateProgress.error && (
                              <span className="min-w-0 break-words text-[11.5px] text-[var(--danger)]">
                                {updateProgress.error}
                              </span>
                            )}
                          </div>
                        )}
                      </>
                    )}
                  </div>
                )}
              </div>

              <div className="flex flex-col gap-1.5">
                <SettingRow
                  icon="shieldCheck"
                  title={t("privacyPledgeTitle")}
                  desc={t("privacyPledgeDesc")}
                >
                  <StatusPill tone="green">MIT OSS</StatusPill>
                </SettingRow>
                <SettingRow icon="code" title={t("ackTitle")} desc={t("ackDesc")}>
                  <button
                    onClick={() => {
                      const prevLang = settings.language;
                      void setSettings(DEFAULT_SETTINGS)
                        .then(() =>
                          flashToast(
                            prevLang === "en-US"
                              ? "Restored default settings"
                              : "已恢复默认设置",
                            "success"
                          )
                        )
                        .catch((err) => flashToast(String(err), "error"));
                    }}
                    className="flex h-7 cursor-pointer items-center gap-1 rounded-[6px] border px-2.5 text-[11.5px] hover:bg-[var(--bg-subtle-hover)]"
                    style={{ background: "var(--bg-card)", borderColor: "var(--border-2)" }}
                  >
                    <Icon name="rotateCcw" size={12} />
                    <span>{t("resetDefaults")}</span>
                  </button>
                </SettingRow>
              </div>
            </>
          )}
          </div>
        </main>
      </div>

      {toast && (
        <div
          className="fixed bottom-5 left-1/2 z-50 max-w-[80vw] -translate-x-1/2 rounded-full border px-4 py-1.5 text-[12px] font-medium shadow-xl backdrop-blur-md"
          style={
            toast.tone === "success"
              ? {
                  background: "var(--bg-acrylic-strong)",
                  borderColor: "var(--success-border)",
                  color: "var(--success)",
                }
              : toast.tone === "error"
              ? {
                  background: "var(--bg-acrylic-strong)",
                  borderColor: "var(--danger)",
                  color: "var(--danger)",
                }
              : {
                  background: "#121216F0",
                  borderColor: "rgba(255,255,255,0.16)",
                  color: "#F4F4F6",
                }
          }
        >
          {toast.msg}
        </div>
      )}
    </div>
  );
};

const SectionLabel: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <div className="-mb-2 text-[12px] font-semibold text-[var(--fg-secondary)]">{children}</div>
);

const SettingRow: React.FC<{
  icon: IconName;
  title: string;
  desc: string;
  children: React.ReactNode;
}> = ({ icon, title, desc, children }) => (
  <div
    className="flex items-center justify-between gap-4 rounded-[8px] border px-4 py-3 transition hover:bg-[var(--bg-card-hover)]"
    style={{ background: "var(--bg-card)", borderColor: "var(--border-1)" }}
  >
    <div className="flex min-w-0 items-center gap-3">
      <div
        className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[7px] border text-[var(--accent)]"
        style={{ background: "var(--bg-subtle)", borderColor: "var(--border-1)" }}
      >
        <Icon name={icon} size={15} />
      </div>
      <div className="min-w-0">
        <div className="text-[13.5px] font-medium">{title}</div>
        <div className="text-[12px] text-[var(--fg-secondary)]">{desc}</div>
      </div>
    </div>
    {children}
  </div>
);

const FluentToggle: React.FC<{ checked: boolean; onChange: (next: boolean) => void }> = ({
  checked,
  onChange,
}) => (
  <button
    role="switch"
    aria-checked={checked}
    onClick={() => onChange(!checked)}
    className="relative h-5 w-10 shrink-0 cursor-pointer rounded-full border transition"
    style={{
      background: checked ? "var(--accent-solid)" : "transparent",
      borderColor: checked ? "var(--accent-solid)" : "var(--border-3)",
    }}
  >
    <span
      style={{
        transform: checked ? "translateX(20px)" : "translateX(0px)",
        background: checked ? "var(--accent-on-solid)" : "var(--fg-secondary)",
        transition: "transform var(--dur-mid) var(--ease-fluent)",
      }}
      className="absolute left-[3px] top-[3px] block h-3 w-3 rounded-full"
    />
  </button>
);

const StatusPill: React.FC<{ tone: "green" | "blue" | "amber"; children: React.ReactNode }> = ({
  tone,
  children,
}) => {
  const styles = {
    green: { bg: "var(--success-soft)", fg: "var(--success)", bd: "var(--success-border)" },
    blue: { bg: "var(--accent-soft)", fg: "var(--accent)", bd: "var(--accent-border)" },
    amber: { bg: "var(--warning-soft)", fg: "var(--warning)", bd: "var(--warning-border)" },
  }[tone];

  return (
    <span
      style={{ background: styles.bg, color: styles.fg, borderColor: styles.bd }}
      className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-semibold whitespace-nowrap"
    >
      {children}
    </span>
  );
};

const SecretField: React.FC<{
  label: string;
  keyName: string;
  configured: boolean;
  value: string;
  onChange: (v: string) => void;
  onSave: () => void;
  zh: boolean;
}> = ({ label, configured, value, onChange, onSave, zh }) => (
  <div className="flex flex-col gap-1 text-[11.5px] text-[var(--fg-secondary)]">
    <div className="flex items-center justify-between">
      <span>{label}</span>
      <span className="flex items-center gap-1 text-[11px] text-[var(--success)]">
        <Icon name="lock" size={11} />
        <span>
          {configured
            ? zh
              ? "已通过 Windows DPAPI 加密保存"
              : "Encrypted via Windows DPAPI"
            : zh
            ? "未配置 · 将经 DPAPI 加密落盘"
            : "Not set · Protected by DPAPI"}
        </span>
      </span>
    </div>
    <div className="flex items-center gap-2">
      <input
        type="password"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={
          configured
            ? zh
              ? "输入新密钥以覆盖，或留空点保存以清除"
              : "Enter new key to replace, or save blank to clear"
            : zh
            ? "输入 API 密钥..."
            : "Enter API key..."
        }
        className="mono h-8 flex-1 rounded-[6px] border px-2.5 text-[12px] text-[var(--fg-primary)]"
        style={{ background: "var(--bg-input)", borderColor: "var(--border-2)" }}
      />
      <button
        onClick={onSave}
        className="h-8 cursor-pointer rounded-[6px] border px-3 text-[12px] font-medium transition hover:bg-[var(--bg-subtle-hover)]"
        style={{ background: "var(--bg-card)", borderColor: "var(--border-2)", color: "var(--fg-primary)" }}
      >
        {zh ? "加密保存" : "Save"}
      </button>
    </div>
  </div>
);
