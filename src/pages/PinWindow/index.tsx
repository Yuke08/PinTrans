import React, { useCallback, useEffect, useRef, useState } from "react";
import { getCurrentWindow, PhysicalSize } from "@tauri-apps/api/window";
import { save } from "@tauri-apps/plugin-dialog";
import { Icon } from "@/components/Icons";
import { renderTranslatedFromPngBytes } from "@/components/InPlaceTranslateView";
import { OcrSelectableLayer } from "@/components/OcrSelectableLayer";
import { useSettingsStore } from "@/stores/settingsStore";
import { translate } from "@/i18n";
import {
  closePin,
  copyImageToClipboard,
  copyTextToClipboard,
  getPinImageBytes,
  getPinMeta,
  isTauri,
  runPinOcr,
  runPinTranslate,
  saveImageToFile,
  showPinContextMenu,
  updatePinTranslatedImage,
} from "@/lib/tauri";
import type { OcrLine, OcrResult, PinMeta } from "@/types";

export const PinWindow: React.FC = () => {
  const { settings } = useSettingsStore();
  const t = useCallback((k: string) => translate(settings.language, k), [settings.language]);

  const pinId = new URLSearchParams(window.location.search).get("id") ?? "";

  const [meta, setMeta] = useState<PinMeta | null>(null);
  const [origUrl, setOrigUrl] = useState<string>("");
  const [transUrl, setTransUrl] = useState<string>("");
  const [origBytes, setOrigBytes] = useState<Uint8Array | null>(null);
  const [transBytes, setTransBytes] = useState<Uint8Array | null>(null);

  const [showTranslated, setShowTranslated] = useState(false);
  const [zoom, setZoom] = useState(100);
  const [opacity, setOpacity] = useState(100);
  const [hudText, setHudText] = useState<string | null>(null);
  const [menuPos, setMenuPos] = useState<{ x: number; y: number } | null>(null);
  const [ocrLoading, setOcrLoading] = useState(false);
  const [ocrResult, setOcrResult] = useState<OcrResult | null>(null);
  const [selectedOcrIds, setSelectedOcrIds] = useState<Set<string>>(new Set());
  const [trLoading, setTrLoading] = useState(false);
  const [sweepKey, setSweepKey] = useState(0);

  const basePhysSizeRef = useRef<{ w: number; h: number }>({ w: 480, h: 320 });
  const transUrlRef = useRef<string>("");
  const hudTimer = useRef<number | null>(null);

  const flashHud = useCallback((text: string) => {
    setHudText(text);
    if (hudTimer.current) window.clearTimeout(hudTimer.current);
    hudTimer.current = window.setTimeout(() => setHudText(null), 1150);
  }, []);

  useEffect(() => {
    if (!pinId || !isTauri()) return;
    let disposed = false;
    let url1 = "";
    let url2 = "";

    (async () => {
      try {
        const m = await getPinMeta(pinId);
        if (disposed) return;
        setMeta(m);
        basePhysSizeRef.current = {
          w: Math.max(80, m.width),
          h: Math.max(60, m.height),
        };

        const bytes = await getPinImageBytes(pinId, "original");
        if (disposed) return;
        setOrigBytes(bytes);
        url1 = URL.createObjectURL(new Blob([bytes.buffer as ArrayBuffer], { type: "image/png" }));
        setOrigUrl(url1);

        if (m.hasTranslated) {
          const tBytes = await getPinImageBytes(pinId, "translated");
          if (disposed) return;
          setTransBytes(tBytes);
          url2 = URL.createObjectURL(
            new Blob([tBytes.buffer as ArrayBuffer], { type: "image/png" })
          );
          transUrlRef.current = url2;
          setTransUrl(url2);
          setShowTranslated(true);
        }
      } catch (err) {
        if (!disposed) {
          flashHud(`Load failed: ${String(err)}`);
        }
      }
    })();

    return () => {
      disposed = true;
      if (url1) URL.revokeObjectURL(url1);
      if (url2) URL.revokeObjectURL(url2);
      if (transUrlRef.current && transUrlRef.current !== url2) {
        URL.revokeObjectURL(transUrlRef.current);
      }
    };
  }, [pinId, flashHud]);

  const applyZoom = useCallback(
    async (nextZoom: number) => {
      const clamped = Math.max(30, Math.min(300, nextZoom));
      setZoom(clamped);
      flashHud(`${clamped}%`);
      if (isTauri()) {
        const w = Math.max(80, Math.round((basePhysSizeRef.current.w * clamped) / 100));
        const h = Math.max(60, Math.round((basePhysSizeRef.current.h * clamped) / 100));
        await getCurrentWindow().setSize(new PhysicalSize(w, h));
      }
    },
    [flashHud]
  );

  const applyOpacity = useCallback(
    (nextOp: number) => {
      const clamped = Math.max(25, Math.min(100, nextOp));
      setOpacity(clamped);
      flashHud(`Opacity ${clamped}%`);
    },
    [flashHud]
  );

  const handleClose = useCallback(async () => {
    if (pinId) {
      await closePin(pinId);
    } else if (isTauri()) {
      await getCurrentWindow().destroy();
    }
  }, [pinId]);

  const handleCopy = useCallback(async () => {
    const bytes = showTranslated && transBytes ? transBytes : origBytes;
    if (!bytes) return;
    try {
      await copyImageToClipboard(bytes);
      flashHud(t("pinCopied"));
    } catch (err) {
      flashHud(`Copy failed: ${String(err)}`);
    } finally {
      setMenuPos(null);
    }
  }, [showTranslated, transBytes, origBytes, flashHud, t]);

  const handleSave = useCallback(async () => {
    const bytes = showTranslated && transBytes ? transBytes : origBytes;
    if (!bytes) return;
    setMenuPos(null);
    try {
      if (isTauri()) {
        await getCurrentWindow().setAlwaysOnTop(false);
      }
      const path = await save({
        defaultPath: `PinTrans_Pin_${Date.now()}.png`,
        filters: [{ name: "PNG Image", extensions: ["png"] }],
      });
      if (!path) return;
      await saveImageToFile(path, bytes);
      flashHud(t("pinSaved"));
    } catch (err) {
      flashHud(`Save failed: ${String(err)}`);
    } finally {
      if (isTauri()) {
        void getCurrentWindow().setAlwaysOnTop(true);
      }
    }
  }, [showTranslated, transBytes, origBytes, flashHud, t]);

  const handleToggleOcr = useCallback(async () => {
    if (ocrResult) {
      setOcrResult(null);
      setSelectedOcrIds(new Set());
      return;
    }
    if (!pinId) return;
    setOcrLoading(true);
    flashHud(settings.language === "zh-CN" ? "离线 OCR 识别中..." : "OCR...");
    try {
      const res = await runPinOcr(pinId, "ch");
      setOcrResult(res);
      setSelectedOcrIds(new Set());
      flashHud(
        res.rawLines.length > 0
          ? `OCR · ${res.rawLines.length} lines (${res.elapsedMs}ms)`
          : settings.language === "zh-CN"
          ? "未检测到文字"
          : "No text detected"
      );
    } catch (err) {
      flashHud(`OCR Error: ${String(err)}`);
    } finally {
      setOcrLoading(false);
    }
  }, [ocrResult, pinId, flashHud, settings.language]);

  const handleCopyOcr = useCallback(
    async (all: boolean) => {
      if (!ocrResult) return;
      const lines = all
        ? ocrResult.rawLines
        : ocrResult.rawLines.filter((l) => selectedOcrIds.has(l.id));
      if (lines.length === 0) return;
      await copyTextToClipboard(lines.map((l) => l.text).join("\n"));
      flashHud(
        settings.language === "zh-CN"
          ? `已复制 ${lines.length} 处文本`
          : `Copied ${lines.length} lines`
      );
    },
    [ocrResult, selectedOcrIds, flashHud, settings.language]
  );

  const handleQuickCopyLine = useCallback(
    async (line: OcrLine) => {
      await copyTextToClipboard(line.text);
      flashHud(settings.language === "zh-CN" ? "已复制该行" : "Copied line");
    },
    [flashHud, settings.language]
  );

  const handleTranslatePin = useCallback(async () => {
    if (!pinId || !origBytes || trLoading) return;
    setTrLoading(true);
    setOcrResult(null);
    setSelectedOcrIds(new Set());
    flashHud(settings.language === "zh-CN" ? "正在原位翻译..." : "Translating...");
    try {
      const res = await runPinTranslate(pinId, "auto");
      if (res.blocks.length === 0) {
        flashHud(settings.language === "zh-CN" ? "未检测到可翻译文字" : "No text found");
        return;
      }
      const rendered = await renderTranslatedFromPngBytes(origBytes, res.blocks);
      await updatePinTranslatedImage(pinId, rendered);
      setTransBytes(rendered);
      const nextUrl = URL.createObjectURL(
        new Blob([rendered.buffer as ArrayBuffer], { type: "image/png" })
      );
      transUrlRef.current = nextUrl;
      setTransUrl((prev) => {
        if (prev) URL.revokeObjectURL(prev);
        return nextUrl;
      });
      setMeta((m) => (m ? { ...m, hasTranslated: true } : m));
      setShowTranslated(true);
      setSweepKey((k) => k + 1);
      flashHud(`${res.providerUsed} · ${res.elapsedMs}ms`);
    } catch (err) {
      flashHud(String(err));
    } finally {
      setTrLoading(false);
    }
  }, [pinId, origBytes, trLoading, flashHud, settings.language]);

  // Keyboard shortcuts (Esc close/exit OCR, O toggle OCR, Tab switch orig/trans, Ctrl+C copy, Ctrl+S save)
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        if (ocrResult) {
          setOcrResult(null);
          setSelectedOcrIds(new Set());
        } else {
          void handleClose();
        }
      } else if (e.key.toLowerCase() === "o" && !e.ctrlKey && !e.altKey) {
        e.preventDefault();
        void handleToggleOcr();
      } else if (e.key.toLowerCase() === "t" && !e.ctrlKey && !e.altKey) {
        e.preventDefault();
        void handleTranslatePin();
      } else if (e.key === "Tab" && meta?.hasTranslated) {
        e.preventDefault();
        setShowTranslated((v) => {
          const next = !v;
          if (next) setSweepKey((k) => k + 1);
          flashHud(next ? "译图" : "原图");
          return next;
        });
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "c") {
        e.preventDefault();
        if (ocrResult) {
          void handleCopyOcr(selectedOcrIds.size === 0);
        } else {
          void handleCopy();
        }
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        void handleSave();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [
    ocrResult,
    selectedOcrIds,
    handleClose,
    handleCopy,
    handleCopyOcr,
    handleSave,
    handleToggleOcr,
    handleTranslatePin,
    meta,
    flashHud,
  ]);

  const onWheel = (e: React.WheelEvent) => {
    const delta = e.deltaY < 0 ? 10 : -10;
    if (e.ctrlKey || e.shiftKey) {
      applyOpacity(opacity + delta);
    } else {
      void applyZoom(zoom + delta);
    }
  };

  const onMouseDown = (e: React.MouseEvent) => {
    setMenuPos(null);
    if (e.button !== 0 || e.detail >= 2 || (e.target as HTMLElement).closest("[data-pin-ui]")) {
      return;
    }
    if (isTauri()) {
      void getCurrentWindow().startDragging();
    }
  };

  const onDoubleClick = (e: React.MouseEvent) => {
    if ((e.target as HTMLElement).closest("[data-pin-ui]")) return;
    void handleClose();
  };

  // Listen for native Windows popup menu selections (window-scoped & StrictMode-safe)
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void getCurrentWindow()
      .listen<string>("pin:menu-action", (event) => {
        switch (event.payload) {
          case "toggle_translated":
            setShowTranslated((v) => {
              const next = !v;
              if (next) setSweepKey((k) => k + 1);
              flashHud(next ? "译图" : "原图");
              return next;
            });
            break;
          case "ocr":
            void handleToggleOcr();
            break;
          case "translate":
            void handleTranslatePin();
            break;
          case "copy":
            void handleCopy();
            break;
          case "save":
            void handleSave();
            break;
          case "reset":
            void applyZoom(100);
            applyOpacity(100);
            break;
          case "close":
            void handleClose();
            break;
        }
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [applyZoom, applyOpacity, flashHud, handleClose, handleCopy, handleSave, handleToggleOcr, handleTranslatePin]);

  const onContextMenu = (e: React.MouseEvent) => {
    e.preventDefault();
    if (isTauri() && pinId) {
      void showPinContextMenu(pinId, Boolean(meta?.hasTranslated), settings.language);
      return;
    }
    const x = Math.min(e.clientX, Math.max(8, window.innerWidth - 220));
    const y = Math.min(e.clientY, Math.max(8, window.innerHeight - 230));
    setMenuPos({ x, y });
  };

  const activeSrc = showTranslated && transUrl ? transUrl : origUrl;

  return (
    <div
      style={{ opacity: opacity / 100 }}
      className="group relative h-screen w-screen overflow-hidden rounded-[10px] border border-[var(--border-2)] bg-transparent shadow-2xl"
      onWheel={onWheel}
      onMouseDown={onMouseDown}
      onDoubleClick={onDoubleClick}
      onContextMenu={onContextMenu}
    >
      {activeSrc && (
        <img
          src={activeSrc}
          alt="Pinned capture"
          draggable={false}
          className="block h-full w-full object-contain"
        />
      )}

      {showTranslated && sweepKey > 0 && (
        <div key={sweepKey} className="scan-reveal-beam z-25" />
      )}

      {/* Secondary In-Pin WeChat-Style OCR Layer */}
      {ocrResult && (
        <OcrSelectableLayer
          result={ocrResult}
          selectedIds={selectedOcrIds}
          onChangeSelected={setSelectedOcrIds}
          onQuickCopyLine={(line) => void handleQuickCopyLine(line)}
        />
      )}

      {/* Compact Floating OCR Copy Capsule inside Pin */}
      {ocrResult && (
        <div
          data-pin-ui
          className="animate-fly-in absolute bottom-2.5 left-1/2 z-40 flex -translate-x-1/2 items-center gap-1.5 rounded-full border border-white/15 bg-[#141418]/90 px-2.5 py-1 text-[11px] text-[#F4F4F6] shadow-xl backdrop-blur-md whitespace-nowrap"
        >
          <button
            disabled={selectedOcrIds.size === 0}
            onClick={() => void handleCopyOcr(false)}
            className="cursor-pointer rounded-full bg-[#0067C0] px-2 py-0.5 font-medium text-white disabled:opacity-40"
          >
            {settings.language === "zh-CN"
              ? `复制选中 (${selectedOcrIds.size})`
              : `Copy (${selectedOcrIds.size})`}
          </button>
          <button
            onClick={() => void handleCopyOcr(true)}
            className="cursor-pointer rounded-full px-2 py-0.5 hover:bg-white/15"
          >
            {settings.language === "zh-CN" ? "复制全部" : "Copy All"}
          </button>
          <button
            onClick={() => {
              setOcrResult(null);
              setSelectedOcrIds(new Set());
            }}
            className="flex h-5 w-5 cursor-pointer items-center justify-center rounded-full hover:bg-white/15"
          >
            <Icon name="x" size={11} />
          </button>
        </div>
      )}

      {/* Hover-Only Minimal Micro-Capsule (Snipaste Minimalism: Zero Idle Chrome) */}
      <div
        data-pin-ui
        className="absolute right-2.5 top-2.5 z-30 flex -translate-y-1 items-center gap-0.5 rounded-full border border-white/15 bg-[#141418]/84 p-0.5 opacity-0 shadow-lg backdrop-blur-md transition duration-150 group-hover:translate-y-0 group-hover:opacity-100"
      >
        {meta?.hasTranslated ? (
          <button
            onClick={() => {
              setShowTranslated((v) => {
                const next = !v;
                if (next) setSweepKey((k) => k + 1);
                flashHud(next ? "译图" : "原图");
                return next;
              });
            }}
            className={`flex h-6 cursor-pointer items-center gap-1 rounded-full px-2 text-[11px] font-medium text-white transition ${
              showTranslated ? "bg-[#0067C0]" : "hover:bg-white/15"
            }`}
          >
            <Icon name="compare" size={12} />
            <span>{t("pinToggle")}</span>
          </button>
        ) : (
          <button
            onClick={() => void handleTranslatePin()}
            className="flex h-6 cursor-pointer items-center gap-1 rounded-full px-2 text-[11px] font-medium text-[#F4F4F6] hover:bg-white/15"
          >
            <Icon name="languages" size={12} />
            <span>{trLoading ? "..." : t("btnTranslate")}</span>
          </button>
        )}
        <button
          onClick={() => void handleToggleOcr()}
          className={`flex h-6 cursor-pointer items-center gap-1 rounded-full px-2 text-[11px] font-medium text-[#F4F4F6] ${
            ocrResult || ocrLoading ? "bg-[#0067C0]" : "hover:bg-white/15"
          }`}
        >
          <Icon name="textSelect" size={12} />
          <span>{ocrLoading ? "..." : "OCR"}</span>
        </button>
        <button
          onClick={() => void handleClose()}
          className="flex h-6 w-6 cursor-pointer items-center justify-center rounded-full text-[#F4F4F6] hover:bg-[#D92B3A]"
        >
          <Icon name="x" size={12} />
        </button>
      </div>

      {/* Translucent Zoom / Opacity / Action HUD Pill */}
      {hudText && (
        <div className="mono pointer-events-none absolute bottom-3 left-1/2 z-40 -translate-x-1/2 rounded-full border border-white/15 bg-[#121216]/88 px-3 py-1 text-[12px] font-semibold text-white shadow-xl backdrop-blur-md">
          {hudText}
        </div>
      )}

      {/* Fluent Acrylic Right-Click Context Menu */}
      {menuPos && (
        <div
          data-pin-ui
          style={{
            left: menuPos.x,
            top: menuPos.y,
            background: "var(--bg-acrylic-strong)",
            borderColor: "var(--border-2)",
            boxShadow: "var(--shadow-flyout)",
          }}
          className="animate-fly-in fixed z-50 flex w-[212px] flex-col gap-0.5 rounded-[10px] border p-1.5 backdrop-blur-2xl"
        >
          {meta?.hasTranslated && (
            <PinMenuItem
              icon="compare"
              label={t("pinMenuSwitch")}
              shortcut="Tab"
              onClick={() => {
                setShowTranslated((v) => !v);
                setMenuPos(null);
              }}
            />
          )}
          <PinMenuItem
            icon="textSelect"
            label={t("pinMenuOcr")}
            shortcut="O"
            onClick={() => {
              setMenuPos(null);
              void handleToggleOcr();
            }}
          />
          <PinMenuItem
            icon="languages"
            label={t("btnTranslate")}
            shortcut="T"
            onClick={() => {
              setMenuPos(null);
              void handleTranslatePin();
            }}
          />
          <div className="my-1 h-px bg-[var(--border-1)]" />
          <PinMenuItem
            icon="copy"
            label={t("pinMenuCopy")}
            shortcut="Ctrl+C"
            onClick={() => void handleCopy()}
          />
          <PinMenuItem
            icon="save"
            label={t("pinMenuSave")}
            shortcut="Ctrl+S"
            onClick={() => void handleSave()}
          />
          <div className="my-1 h-px bg-[var(--border-1)]" />
          <PinMenuItem
            icon="rotateCcw"
            label={t("pinMenuReset")}
            shortcut="1:1"
            onClick={() => {
              void applyZoom(100);
              applyOpacity(100);
              setMenuPos(null);
            }}
          />
          <PinMenuItem
            icon="x"
            label={t("pinMenuClose")}
            shortcut="Esc"
            danger
            onClick={() => void handleClose()}
          />
        </div>
      )}
    </div>
  );
};

interface PinMenuItemProps {
  icon: Parameters<typeof Icon>[0]["name"];
  label: string;
  shortcut?: string;
  danger?: boolean;
  onClick: () => void;
}

const PinMenuItem: React.FC<PinMenuItemProps> = ({
  icon,
  label,
  shortcut,
  danger,
  onClick,
}) => (
  <button
    onClick={onClick}
    className={`flex w-full cursor-pointer items-center justify-between rounded-[6px] px-2.5 py-1.5 text-left text-[12.5px] transition hover:bg-[var(--bg-subtle-hover)] ${
      danger ? "text-[var(--danger)]" : "text-[var(--fg-primary)]"
    }`}
  >
    <span className="flex items-center gap-2">
      <Icon name={icon} size={14} className={danger ? "text-[var(--danger)]" : "text-[var(--fg-secondary)]"} />
      <span>{label}</span>
    </span>
    {shortcut && <span className="mono text-[11px] text-[var(--fg-tertiary)]">{shortcut}</span>}
  </button>
);
