import React, { useCallback, useEffect, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Icon } from "@/components/Icons";
import { AnnotationCanvas, exportSelectionPng } from "@/components/AnnotationCanvas";
import {
  exportTranslatedSelectionPng,
  InPlaceTranslateView,
} from "@/components/InPlaceTranslateView";
import { OcrSelectableLayer } from "@/components/OcrSelectableLayer";
import { useSettingsStore } from "@/stores/settingsStore";
import { translate } from "@/i18n";
import {
  copyCaptureRegion,
  copyImageToClipboard,
  copyTextToClipboard,
  createPin,
  createPinFromCapture,
  dismissCapture,
  formatLocalSaveFilename,
  getCaptureImageBytes,
  getCaptureImageUrl,
  getCaptureSession,
  isTauri,
  notifyCaptureReady,
  pickSaveImagePath,
  runInPlaceTranslate,
  runOcr,
  saveCaptureRegion,
  saveImageToFile,
} from "@/lib/tauri";
import type {
  AnnotationTool,
  CaptureMetadata,
  DetectedWindow,
  InPlaceTranslateResult,
  OcrLine,
  OcrResult,
  SelectionRect,
  VectorAnnotation,
} from "@/types";

const PALETTE = ["#D92B3A", "#F7630C", "#EAB308", "#0F7B0F", "#0067C0", "#FFFFFF"];
const STROKES = [2, 3, 5];

function getMosaicBlockSize(strokeWidth: number): number {
  if (strokeWidth <= 2) return 14;
  if (strokeWidth <= 3) return 20;
  return 28;
}

function getTextFontSize(strokeWidth: number): number {
  if (strokeWidth <= 2) return 18;
  if (strokeWidth <= 3) return 24;
  return 34;
}

type ResizeHandle = "nw" | "n" | "ne" | "e" | "se" | "s" | "sw" | "w";

type DragState =
  | {
      kind: "create";
      originX: number;
      originY: number;
      originRawX: number;
      originRawY: number;
      pendingWin: DetectedWindow | null;
    }
  | { kind: "move"; startX: number; startY: number; initial: SelectionRect }
  | { kind: "resize"; handle: ResizeHandle; startX: number; startY: number; initial: SelectionRect };

const HANDLES: Array<{ id: ResizeHandle; cls: string; cursor: string }> = [
  { id: "nw", cls: "-top-1 -left-1", cursor: "nwse-resize" },
  { id: "n", cls: "-top-1 left-1/2 -translate-x-1/2", cursor: "ns-resize" },
  { id: "ne", cls: "-top-1 -right-1", cursor: "nesw-resize" },
  { id: "e", cls: "top-1/2 -right-1 -translate-y-1/2", cursor: "ew-resize" },
  { id: "se", cls: "-bottom-1 -right-1", cursor: "nwse-resize" },
  { id: "s", cls: "-bottom-1 left-1/2 -translate-x-1/2", cursor: "ns-resize" },
  { id: "sw", cls: "-bottom-1 -left-1", cursor: "nesw-resize" },
  { id: "w", cls: "top-1/2 -left-1 -translate-y-1/2", cursor: "ew-resize" },
];

/**
 * Finds the best smart-detected window or child pane at physical canvas coordinates `(px, py)`
 * while strictly respecting top-level Z-order occlusion.
 */
function findDetectedWindowAt(
  windows: DetectedWindow[],
  px: number,
  py: number,
  preferParent: boolean
): { target: DetectedWindow; parent: DetectedWindow; isChild: boolean } | null {
  const top = windows.find(
    (w) => px >= w.x && px <= w.x + w.width && py >= w.y && py <= w.y + w.height
  );
  if (!top) return null;

  if (!preferParent && top.children && top.children.length > 0) {
    const edgeMargin = 12;
    const titleBarZone = 34;
    const nearOuterEdge =
      px - top.x < edgeMargin ||
      top.x + top.width - px < edgeMargin ||
      py - top.y < titleBarZone ||
      top.y + top.height - py < edgeMargin;

    if (!nearOuterEdge) {
      let bestChild: DetectedWindow | null = null;
      let bestArea = Number.POSITIVE_INFINITY;
      for (const child of top.children) {
        if (
          px >= child.x &&
          px <= child.x + child.width &&
          py >= child.y &&
          py <= child.y + child.height
        ) {
          const area = child.width * child.height;
          if (area < bestArea) {
            bestArea = area;
            bestChild = child;
          }
        }
      }
      if (bestChild) {
        return { target: bestChild, parent: top, isChild: true };
      }
    }
  }

  return { target: top, parent: top, isChild: false };
}

/**
 * Waits for 2 animation frames (with a safety timeout) while the capture window is DWM-cloaked
 * and logically visible, guaranteeing Blink + WebView2 DirectComposition has painted & committed
 * the decoded screenshot before uncloaking.
 */
function waitForCommittedPaint(): Promise<void> {
  return new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (!done) {
        done = true;
        resolve();
      }
    };
    const timer = window.setTimeout(finish, 120);
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        window.clearTimeout(timer);
        finish();
      });
    });
  });
}

/**
 * 4 lightweight GPU-composited scrim strips surrounding a clear cutout rect.
 * Avoids the massive rasterization overhead of `box-shadow: 0 0 0 9999px` on 4K displays.
 */
const HoleScrim: React.FC<{ rect: SelectionRect; bgClass: string; visible?: boolean }> = ({
  rect,
  bgClass,
  visible = true,
}) => {
  const x = Math.max(0, rect.x);
  const y = Math.max(0, rect.y);
  const w = Math.max(0, rect.w);
  const h = Math.max(0, rect.h);
  const fadeCls = "transition-opacity duration-110 ease-out";
  const opacity = visible ? 1 : 0;
  return (
    <>
      <div
        className={`pointer-events-none fixed left-0 right-0 top-0 z-10 ${bgClass} ${fadeCls}`}
        style={{ height: y, opacity }}
      />
      <div
        className={`pointer-events-none fixed bottom-0 left-0 right-0 z-10 ${bgClass} ${fadeCls}`}
        style={{ top: y + h, opacity }}
      />
      <div
        className={`pointer-events-none fixed left-0 z-10 ${bgClass} ${fadeCls}`}
        style={{ top: y, height: h, width: x, opacity }}
      />
      <div
        className={`pointer-events-none fixed right-0 z-10 ${bgClass} ${fadeCls}`}
        style={{ top: y, height: h, left: x + w, opacity }}
      />
    </>
  );
};

export const CaptureOverlay: React.FC = () => {
  const { settings } = useSettingsStore();
  const t = useCallback((k: string) => translate(settings.language, k), [settings.language]);

  const bgImgRef = useRef<HTMLImageElement | null>(null);
  const magCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const magBoxRef = useRef<HTMLDivElement | null>(null);
  const magPosRef = useRef<HTMLSpanElement | null>(null);
  const magSwatchRef = useRef<HTMLElement | null>(null);
  const magColorRef = useRef<HTMLSpanElement | null>(null);

  const fallbackBlobUrlRef = useRef<string | null>(null);
  const loadSeqRef = useRef(0);
  const trSeqRef = useRef(0);
  const actionBusyRef = useRef(false);
  const textCommittedRef = useRef(false);
  const textInputRef = useRef<HTMLInputElement | null>(null);
  const hoveredWinRef = useRef<DetectedWindow | null>(null);
  const hoveredParentRef = useRef<DetectedWindow | null>(null);
  const preferParentWinRef = useRef(false);
  const cursorRef = useRef<{ x: number; y: number } | null>(null);
  const pixelColorRef = useRef<{ hex: string; rgb: string }>({
    hex: "#000000",
    rgb: "0, 0, 0",
  });
  const showRgbRef = useRef(false);

  const [session, setSession] = useState<CaptureMetadata | null>(null);
  const [imageReady, setImageReady] = useState(false);
  const [scrimRevealed, setScrimRevealed] = useState(false);
  const [viewport, setViewport] = useState<{ w: number; h: number }>({
    w: typeof window !== "undefined" ? window.innerWidth : 1920,
    h: typeof window !== "undefined" ? window.innerHeight : 1080,
  });

  // Selection, Move, Resize & Smart Window Detection
  const [hoveredWin, setHoveredWin] = useState<DetectedWindow | null>(null);
  const [selection, setSelection] = useState<SelectionRect | null>(null);
  const [dragState, setDragState] = useState<DragState | null>(null);

  // Magnifier display mode (only toggles on Shift keypress, never on mousemove)
  const [showRgb, setShowRgb] = useState(false);

  // Non-destructive Vector Annotations
  const [activeTool, setActiveTool] = useState<AnnotationTool>("none");
  const [activeColor, setActiveColor] = useState("#D92B3A");
  const [strokeWidth, setStrokeWidth] = useState(3);
  const [annotations, setAnnotations] = useState<VectorAnnotation[]>([]);
  const [redoStack, setRedoStack] = useState<VectorAnnotation[]>([]);
  const [draftAnno, setDraftAnno] = useState<VectorAnnotation | null>(null);
  const [textInput, setTextInput] = useState<{ x: number; y: number; value: string } | null>(null);

  // In-Place Offline OCR State (always reads raw un-annotated base pixels)
  const [ocrLoading, setOcrLoading] = useState(false);
  const [ocrResult, setOcrResult] = useState<OcrResult | null>(null);
  const [selectedOcrIds, setSelectedOcrIds] = useState<Set<string>>(new Set());

  // WeChat-Style In-Place Translation State
  const [trLoading, setTrLoading] = useState(false);
  const [trElapsedSec, setTrElapsedSec] = useState(0);
  const [trResult, setTrResult] = useState<InPlaceTranslateResult | null>(null);
  const [targetLang, setTargetLang] = useState<string>("auto");
  const [comparingOriginal, setComparingOriginal] = useState(false);
  const [sweepKey, setSweepKey] = useState(0);

  const [toast, setToast] = useState<string | null>(null);
  const toastTimer = useRef<number | null>(null);

  const flashToast = useCallback((msg: string, durationMs = 2400) => {
    setToast(msg);
    if (toastTimer.current) window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setToast(null), durationMs);
  }, []);

  // Live elapsed timer while translation is in-flight so users see responsive progress
  useEffect(() => {
    if (!trLoading) {
      setTrElapsedSec(0);
      return;
    }
    const startedAt = Date.now();
    setTrElapsedSec(0);
    const id = window.setInterval(() => {
      setTrElapsedSec((Date.now() - startedAt) / 1000);
    }, 200);
    return () => window.clearInterval(id);
  }, [trLoading]);

  // Reliably focus the live text annotation input whenever opened or repositioned
  useEffect(() => {
    if (!textInput) return;
    const raf = requestAnimationFrame(() => {
      textInputRef.current?.focus();
    });
    return () => cancelAnimationFrame(raf);
  }, [textInput?.x, textInput?.y]);

  const clearOverlayState = useCallback(() => {
    hoveredWinRef.current = null;
    hoveredParentRef.current = null;
    preferParentWinRef.current = false;
    cursorRef.current = null;
    if (magBoxRef.current) {
      magBoxRef.current.style.transform = "translate3d(-9999px, -9999px, 0)";
    }
    setSelection(null);
    setHoveredWin(null);
    setDragState(null);
    setAnnotations([]);
    setRedoStack([]);
    setDraftAnno(null);
    setActiveTool("none");
    setTextInput(null);
    setOcrLoading(false);
    setOcrResult(null);
    setSelectedOcrIds(new Set());
    trSeqRef.current += 1;
    setTrLoading(false);
    setTrResult(null);
    setTargetLang("auto");
    setComparingOriginal(false);
  }, []);

  const revokeFallbackUrl = useCallback(() => {
    if (fallbackBlobUrlRef.current) {
      URL.revokeObjectURL(fallbackBlobUrlRef.current);
      fallbackBlobUrlRef.current = null;
    }
  }, []);

  const loadSessionImage = useCallback(
    async (meta: CaptureMetadata) => {
      const seq = ++loadSeqRef.current;
      setSession(meta);
      clearOverlayState();
      setImageReady(false);
      setScrimRevealed(false);
      actionBusyRef.current = false;
      revokeFallbackUrl();

      const img = bgImgRef.current;
      if (!img) {
        await notifyCaptureReady(meta.sessionId);
        return;
      }

      const decodeUrl = async (url: string): Promise<boolean> => {
        img.crossOrigin = "anonymous";
        img.src = url;
        try {
          await img.decode();
          return true;
        } catch {
          return img.complete && img.naturalWidth > 0;
        }
      };

      try {
        // Primary zero-copy path: stream 24-bit BMP directly via custom pintrans:// protocol
        const primaryUrl = getCaptureImageUrl(meta.sessionId);
        let ok = await decodeUrl(primaryUrl);
        if (seq !== loadSeqRef.current) return;

        // Fallback path via IPC binary response if custom protocol is unavailable
        if (!ok) {
          const bytes = await getCaptureImageBytes();
          if (seq !== loadSeqRef.current) return;
          const blob = new Blob([bytes.buffer as ArrayBuffer], { type: "image/bmp" });
          const blobUrl = URL.createObjectURL(blob);
          fallbackBlobUrlRef.current = blobUrl;
          ok = await decodeUrl(blobUrl);
          if (seq !== loadSeqRef.current) return;
        }

        if (ok) {
          setImageReady(true);
          // Immediately detect the window under the cursor on frame 0 (no mousemove required)
          if (
            useSettingsStore.getState().settings.smartWindowDetect &&
            typeof meta.cursorX === "number" &&
            typeof meta.cursorY === "number"
          ) {
            const initialHit = findDetectedWindowAt(
              meta.windows,
              meta.cursorX,
              meta.cursorY,
              false
            );
            hoveredWinRef.current = initialHit?.target ?? null;
            hoveredParentRef.current = initialHit?.parent ?? null;
            setHoveredWin(initialHit?.target ?? null);
          }
        }

        // Window is currently DWM-cloaked + logically visible, so rAF runs at full refresh rate.
        // Wait 2 rAFs so Chromium finishes GPU upload & commits the frame BEFORE atomic uncloak.
        await waitForCommittedPaint();
        if (seq !== loadSeqRef.current) return;

        await notifyCaptureReady(meta.sessionId);
        if (seq !== loadSeqRef.current) return;

        // Smoothly fade in the dimming scrim right after uncloak for a seamless freeze-frame feel
        requestAnimationFrame(() => {
          if (seq === loadSeqRef.current) {
            setScrimRevealed(true);
          }
        });
      } catch (err) {
        console.error("Failed to load capture image:", err);
        if (seq === loadSeqRef.current) {
          await notifyCaptureReady(meta.sessionId);
          setScrimRevealed(true);
        }
      }
    },
    [clearOverlayState, revokeFallbackUrl]
  );

  useEffect(() => {
    const onResize = () => {
      setViewport({ w: window.innerWidth, h: window.innerHeight });
    };
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // Listen to backend pre-warmed capture:ready and capture:clear events (StrictMode-safe & window-scoped)
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlistenReady: (() => void) | undefined;
    let unlistenClear: (() => void) | undefined;
    const win = getCurrentWindow();

    (async () => {
      const existing = await getCaptureSession();
      if (!disposed && existing) {
        await loadSessionImage(existing);
      }
      const fnReady = await win.listen<CaptureMetadata>("capture:ready", (event) => {
        void loadSessionImage(event.payload);
      });
      if (disposed) {
        fnReady();
        return;
      }
      unlistenReady = fnReady;

      const fnClear = await win.listen("capture:clear", () => {
        loadSeqRef.current += 1;
        actionBusyRef.current = false;
        setSession(null);
        clearOverlayState();
        setImageReady(false);
        setScrimRevealed(false);
        revokeFallbackUrl();
        if (bgImgRef.current) {
          bgImgRef.current.removeAttribute("src");
        }
      });
      if (disposed) {
        fnClear();
        return;
      }
      unlistenClear = fnClear;
    })();

    return () => {
      disposed = true;
      unlistenReady?.();
      unlistenClear?.();
      revokeFallbackUrl();
    };
  }, [loadSessionImage, clearOverlayState, revokeFallbackUrl]);

  const toCanvasCoordsRaw = useCallback(
    (clientX: number, clientY: number) => {
      const img = bgImgRef.current;
      const srcW = img?.naturalWidth || session?.width || 0;
      const srcH = img?.naturalHeight || session?.height || 0;
      if (!img || srcW === 0 || srcH === 0) return { x: clientX, y: clientY };
      const rect = img.getBoundingClientRect();
      const scaleX = srcW / Math.max(1, rect.width);
      const scaleY = srcH / Math.max(1, rect.height);
      return {
        x: Math.max(0, Math.min(srcW, (clientX - rect.left) * scaleX)),
        y: Math.max(0, Math.min(srcH, (clientY - rect.top) * scaleY)),
      };
    },
    [session]
  );

  const toCanvasCoords = useCallback(
    (clientX: number, clientY: number) => {
      const raw = toCanvasCoordsRaw(clientX, clientY);
      return {
        x: Math.round(raw.x),
        y: Math.round(raw.y),
      };
    },
    [toCanvasCoordsRaw]
  );

  const toCssRect = useCallback(
    (r: SelectionRect) => {
      const img = bgImgRef.current;
      const srcW = img?.naturalWidth || session?.width || 0;
      const srcH = img?.naturalHeight || session?.height || 0;
      if (!img || srcW === 0 || srcH === 0) return r;
      const rect = img.getBoundingClientRect();
      const scaleX = rect.width / Math.max(1, srcW);
      const scaleY = rect.height / Math.max(1, srcH);
      return {
        x: r.x * scaleX,
        y: r.y * scaleY,
        w: r.w * scaleX,
        h: r.h * scaleY,
      };
    },
    [session]
  );

  // Draw 11x7 Pixel Magnifier and update position/color directly via DOM refs (zero React re-renders)
  const updateMagnifierDirect = useCallback(
    (clientX: number, clientY: number, px: number, py: number) => {
      const box = magBoxRef.current;
      if (box) {
        const vw = window.innerWidth;
        const vh = window.innerHeight;
        const magLeft = clientX + 24 + 146 > vw ? clientX - 160 : clientX + 20;
        const magTop = clientY + 24 + 150 > vh ? clientY - 162 : clientY + 20;
        box.style.transform = `translate3d(${magLeft}px, ${magTop}px, 0)`;
      }

      if (magPosRef.current) {
        const vx = (session?.originX ?? 0) + px;
        const vy = (session?.originY ?? 0) + py;
        magPosRef.current.textContent = `${vx}, ${vy}`;
      }

      const src = bgImgRef.current;
      const mag = magCanvasRef.current;
      if (!src || !mag || src.naturalWidth === 0 || !src.complete) return;
      const mctx = mag.getContext("2d", { willReadFrequently: true });
      if (!mctx) return;

      const cols = 11;
      const rows = 7;
      const halfX = Math.floor(cols / 2);
      const halfY = Math.floor(rows / 2);
      const sx = Math.max(0, Math.min(src.naturalWidth - 1, px));
      const sy = Math.max(0, Math.min(src.naturalHeight - 1, py));

      mctx.imageSmoothingEnabled = false;
      mctx.clearRect(0, 0, mag.width, mag.height);
      mctx.drawImage(src, sx - halfX, sy - halfY, cols, rows, 0, 0, mag.width, mag.height);

      // Sample center pixel BEFORE drawing grid lines so grid overlay never tints the color reading
      const centerPixel = mctx.getImageData(
        Math.floor(mag.width / 2),
        Math.floor(mag.height / 2),
        1,
        1
      ).data;
      const r = centerPixel[0];
      const g = centerPixel[1];
      const b = centerPixel[2];
      const hex = `#${[r, g, b]
        .map((v) => v.toString(16).padStart(2, "0"))
        .join("")
        .toUpperCase()}`;
      const rgb = `${r}, ${g}, ${b}`;
      pixelColorRef.current = { hex, rgb };

      if (magSwatchRef.current) {
        magSwatchRef.current.style.background = hex;
      }
      if (magColorRef.current) {
        magColorRef.current.textContent = showRgbRef.current ? rgb : hex;
      }

      // Subtle 1px pixel grid lines
      const cellW = mag.width / cols;
      const cellH = mag.height / rows;
      mctx.strokeStyle = "rgba(255,255,255,0.12)";
      mctx.lineWidth = 1;
      mctx.beginPath();
      for (let i = 1; i < cols; i++) {
        const gx = Math.round(i * cellW) + 0.5;
        mctx.moveTo(gx, 0);
        mctx.lineTo(gx, mag.height);
      }
      for (let j = 1; j < rows; j++) {
        const gy = Math.round(j * cellH) + 0.5;
        mctx.moveTo(0, gy);
        mctx.lineTo(mag.width, gy);
      }
      mctx.stroke();
    },
    [session?.originX, session?.originY]
  );

  const handleCopy = useCallback(async () => {
    const src = bgImgRef.current;
    if (actionBusyRef.current || !src || !selection || selection.w < 2 || selection.h < 2) return;
    actionBusyRef.current = true;
    try {
      const hasCustomLayers = annotations.length > 0 || (Boolean(trResult) && !comparingOriginal);
      if (!hasCustomLayers && isTauri()) {
        // Ultra-fast native path: crop & write Win32 CF_DIB + PNG directly in Rust (<10ms)
        await copyCaptureRegion({
          x: selection.x,
          y: selection.y,
          width: selection.w,
          height: selection.h,
        });
      } else {
        const png =
          trResult && !comparingOriginal
            ? await exportTranslatedSelectionPng(src, selection, trResult.blocks, annotations)
            : await exportSelectionPng(src, selection, annotations);
        await copyImageToClipboard(png);
        await dismissCapture();
      }
    } catch (err) {
      flashToast(`Copy failed: ${String(err)}`);
    } finally {
      actionBusyRef.current = false;
    }
  }, [selection, annotations, trResult, comparingOriginal, flashToast]);

  const handlePin = useCallback(async () => {
    const src = bgImgRef.current;
    if (actionBusyRef.current || !src || !selection || !session || selection.w < 2 || selection.h < 2)
      return;
    actionBusyRef.current = true;
    try {
      if (annotations.length === 0 && !trResult && isTauri()) {
        // Ultra-fast native path: zero canvas.toBlob, zero IPC image bytes, instant standby pin handoff
        await createPinFromCapture({
          x: selection.x,
          y: selection.y,
          width: selection.w,
          height: selection.h,
        });
      } else {
        const origPng = await exportSelectionPng(src, selection, annotations);
        const transPng = trResult
          ? await exportTranslatedSelectionPng(src, selection, trResult.blocks, annotations)
          : undefined;
        await createPin({
          pngBytes: origPng,
          translatedPngBytes: transPng,
          x: session.originX + selection.x,
          y: session.originY + selection.y,
          width: selection.w,
          height: selection.h,
        });
      }
    } catch (err) {
      flashToast(`Pin failed: ${String(err)}`);
    } finally {
      actionBusyRef.current = false;
    }
  }, [selection, annotations, session, trResult, flashToast]);

  const handleSave = useCallback(async () => {
    const src = bgImgRef.current;
    if (actionBusyRef.current || !src || !selection || selection.w < 2 || selection.h < 2) return;
    actionBusyRef.current = true;
    let saved = false;
    try {
      if (isTauri()) {
        await getCurrentWindow().setAlwaysOnTop(false);
      }
      const anchor = session
        ? {
            x: session.originX + selection.x + selection.w / 2,
            y: session.originY + selection.y + selection.h / 2,
          }
        : undefined;
      const filePath = await pickSaveImagePath(formatLocalSaveFilename("PinTrans"), anchor);
      if (!filePath) return;

      const hasCustomLayers = annotations.length > 0 || (Boolean(trResult) && !comparingOriginal);
      if (!hasCustomLayers && isTauri()) {
        await saveCaptureRegion(filePath, {
          x: selection.x,
          y: selection.y,
          width: selection.w,
          height: selection.h,
        });
      } else {
        const png =
          trResult && !comparingOriginal
            ? await exportTranslatedSelectionPng(src, selection, trResult.blocks, annotations)
            : await exportSelectionPng(src, selection, annotations);
        await saveImageToFile(filePath, png);
      }
      saved = true;
      await dismissCapture();
    } catch (err) {
      flashToast(`Save failed: ${String(err)}`);
    } finally {
      if (!saved && isTauri()) {
        void getCurrentWindow().setAlwaysOnTop(true);
      }
      actionBusyRef.current = false;
    }
  }, [selection, session, annotations, trResult, comparingOriginal, flashToast]);

  const handleUndo = useCallback(() => {
    setAnnotations((prev) => {
      if (prev.length === 0) return prev;
      const last = prev[prev.length - 1];
      setRedoStack((r) => [...r, last]);
      return prev.slice(0, -1);
    });
  }, []);

  const handleRedo = useCallback(() => {
    setRedoStack((prev) => {
      if (prev.length === 0) return prev;
      const last = prev[prev.length - 1];
      setAnnotations((a) => [...a, last]);
      return prev.slice(0, -1);
    });
  }, []);

  const triggerOcrForSelection = useCallback(
    async (selOverride?: SelectionRect) => {
      const targetSel = selOverride ?? selection;
      const src = bgImgRef.current;
      if (!src || !targetSel || targetSel.w < 8 || targetSel.h < 8) return;

      if (!selOverride && ocrResult) {
        setOcrResult(null);
        setSelectedOcrIds(new Set());
        return;
      }

      setActiveTool("none");
      setOcrLoading(true);
      try {
        const rawPng = await exportSelectionPng(src, targetSel, []);
        const res = await runOcr(rawPng, "ch");
        setOcrResult(res);
        setSelectedOcrIds(new Set());
        if (res.rawLines.length === 0) {
          flashToast(settings.language === "zh-CN" ? "未检测到可识别文字" : "No text detected");
        } else if (res.fallbackNotice) {
          flashToast(res.fallbackNotice, 4000);
        }
      } catch (err) {
        flashToast(`OCR Error: ${String(err)}`);
      } finally {
        setOcrLoading(false);
      }
    },
    [selection, ocrResult, flashToast, settings.language]
  );

  const copyOcrLines = useCallback(
    async (copyAll: boolean) => {
      if (!ocrResult) return;
      const picked = copyAll
        ? ocrResult.rawLines
        : ocrResult.rawLines.filter((l) => selectedOcrIds.has(l.id));
      if (picked.length === 0) return;
      const text = picked.map((l) => l.text).join("\n");
      try {
        await copyTextToClipboard(text);
        flashToast(
          settings.language === "zh-CN"
            ? `已复制 ${picked.length} 处识别文本`
            : `Copied ${picked.length} text lines`
        );
      } catch (err) {
        flashToast(`Copy failed: ${String(err)}`);
      }
    },
    [ocrResult, selectedOcrIds, flashToast, settings.language]
  );

  const handleQuickCopyLine = useCallback(
    async (line: OcrLine) => {
      try {
        await copyTextToClipboard(line.text);
        flashToast(settings.language === "zh-CN" ? "已复制该行文本" : "Copied line");
      } catch (err) {
        flashToast(`Copy failed: ${String(err)}`);
      }
    },
    [flashToast, settings.language]
  );

  const cancelTranslate = useCallback(() => {
    trSeqRef.current += 1;
    setTrLoading(false);
    flashToast(settings.language === "zh-CN" ? "已取消翻译" : "Translation cancelled", 1600);
  }, [flashToast, settings.language]);

  const triggerTranslateForSelection = useCallback(
    async (opts?: { selOverride?: SelectionRect; langOverride?: string; forceRun?: boolean }) => {
      const targetSel = opts?.selOverride ?? selection;
      const src = bgImgRef.current;
      if (!src || !targetSel || targetSel.w < 8 || targetSel.h < 8) return;

      if (!opts?.forceRun && !opts?.selOverride && !opts?.langOverride && trResult) {
        setTrResult(null);
        setComparingOriginal(false);
        return;
      }

      const seq = ++trSeqRef.current;
      const nextLang = opts?.langOverride ?? targetLang;
      setActiveTool("none");
      setOcrResult(null);
      setSelectedOcrIds(new Set());
      setTrLoading(true);
      setComparingOriginal(false);

      try {
        const cached = opts?.selOverride ? null : trResult?.ocr ?? ocrResult ?? null;
        const rawPng = cached ? new Uint8Array(0) : await exportSelectionPng(src, targetSel, []);
        const res = await runInPlaceTranslate({
          pngBytes: rawPng,
          targetLang: nextLang,
          cachedOcr: cached,
        });
        if (seq !== trSeqRef.current) return;
        setTrResult(res);
        setSweepKey((k) => k + 1);
        if (res.blocks.length === 0) {
          flashToast(settings.language === "zh-CN" ? "未检测到可翻译文字" : "No text to translate");
        } else if (res.ocr.fallbackNotice) {
          flashToast(res.ocr.fallbackNotice, 3800);
        }
      } catch (err) {
        if (seq !== trSeqRef.current) return;
        flashToast(`${String(err)}`, 3600);
      } finally {
        if (seq === trSeqRef.current) {
          setTrLoading(false);
        }
      }
    },
    [selection, trResult, ocrResult, targetLang, flashToast, settings.language]
  );

  // Keyboard shortcuts
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const targetTag = (e.target as HTMLElement | null)?.tagName;
      const isEditingField =
        Boolean(textInput) ||
        targetTag === "INPUT" ||
        targetTag === "TEXTAREA" ||
        targetTag === "SELECT";
      if (isEditingField) {
        if (textInput && e.key === "Escape") {
          e.preventDefault();
          textCommittedRef.current = true;
          setTextInput(null);
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        if (trLoading) {
          cancelTranslate();
        } else if (ocrResult) {
          setOcrResult(null);
          setSelectedOcrIds(new Set());
        } else if (trResult) {
          setTrResult(null);
          setComparingOriginal(false);
        } else if (activeTool !== "none") {
          setActiveTool("none");
        } else {
          void dismissCapture();
        }
      } else if (e.key === " " && trResult) {
        e.preventDefault();
        setComparingOriginal((v) => {
          const next = !v;
          if (!next) setSweepKey((k) => k + 1);
          return next;
        });
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "c") {
        if (ocrResult) {
          e.preventDefault();
          void copyOcrLines(selectedOcrIds.size === 0);
        } else if (selection && selection.w >= 2 && selection.h >= 2) {
          e.preventDefault();
          void handleCopy();
        }
      } else if (e.key === "Enter" && selection) {
        e.preventDefault();
        void handleCopy();
      } else if (e.key === "F3" && selection) {
        e.preventDefault();
        void handlePin();
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "z") {
        e.preventDefault();
        handleUndo();
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "y") {
        e.preventDefault();
        handleRedo();
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s" && selection) {
        e.preventDefault();
        void handleSave();
      } else if (e.key.toLowerCase() === "c" && !selection && !e.ctrlKey && !e.altKey) {
        const val = showRgbRef.current
          ? `rgb(${pixelColorRef.current.rgb})`
          : pixelColorRef.current.hex;
        void copyTextToClipboard(val)
          .then(() => flashToast(val))
          .catch((err) => flashToast(`Copy failed: ${String(err)}`));
      } else if (e.key === "Tab" && !selection && session && settings.smartWindowDetect) {
        e.preventDefault();
        preferParentWinRef.current = !preferParentWinRef.current;
        const pt = cursorRef.current
          ? toCanvasCoords(cursorRef.current.x, cursorRef.current.y)
          : { x: session.cursorX ?? 0, y: session.cursorY ?? 0 };
        const hit = findDetectedWindowAt(session.windows, pt.x, pt.y, preferParentWinRef.current);
        hoveredWinRef.current = hit?.target ?? null;
        hoveredParentRef.current = hit?.parent ?? null;
        setHoveredWin(hit?.target ?? null);
      } else if (e.key === "Shift" && !selection) {
        const next = !showRgbRef.current;
        showRgbRef.current = next;
        setShowRgb(next);
        if (magColorRef.current) {
          magColorRef.current.textContent = next
            ? pixelColorRef.current.rgb
            : pixelColorRef.current.hex;
        }
      } else if (selection && !e.ctrlKey && !e.altKey) {
        const k = e.key.toLowerCase();
        if (k === "r") setActiveTool((v) => (v === "rect" ? "none" : "rect"));
        else if (k === "a") setActiveTool((v) => (v === "arrow" ? "none" : "arrow"));
        else if (k === "m") setActiveTool((v) => (v === "mosaic" ? "none" : "mosaic"));
        else if (k === "t") setActiveTool((v) => (v === "text" ? "none" : "text"));
        else if (k === "o") void triggerOcrForSelection();
        else if (k === "e") void triggerTranslateForSelection();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    textInput,
    activeTool,
    ocrResult,
    trLoading,
    trResult,
    cancelTranslate,
    selectedOcrIds,
    selection,
    session,
    settings.smartWindowDetect,
    toCanvasCoords,
    handleCopy,
    handlePin,
    handleSave,
    handleUndo,
    handleRedo,
    copyOcrLines,
    triggerOcrForSelection,
    triggerTranslateForSelection,
    flashToast,
  ]);

  const startResize = (handle: ResizeHandle, e: React.MouseEvent) => {
    e.stopPropagation();
    if (!selection) return;
    setOcrResult(null);
    setSelectedOcrIds(new Set());
    setTrResult(null);
    setComparingOriginal(false);
    const pt = toCanvasCoords(e.clientX, e.clientY);
    setDragState({
      kind: "resize",
      handle,
      startX: pt.x,
      startY: pt.y,
      initial: { ...selection },
    });
  };

  const onStageMouseDown = (e: React.MouseEvent) => {
    if (e.button === 2) {
      if (selection) {
        clearOverlayState();
      } else {
        void dismissCapture();
      }
      return;
    }
    if (e.button !== 0 || (e.target as HTMLElement).closest("[data-capture-ui]")) return;

    const rawPt = toCanvasCoordsRaw(e.clientX, e.clientY);
    const pt = { x: Math.round(rawPt.x), y: Math.round(rawPt.y) };

    if (selection) {
      const inside =
        pt.x >= selection.x &&
        pt.x <= selection.x + selection.w &&
        pt.y >= selection.y &&
        pt.y <= selection.y + selection.h;

      if (inside && activeTool !== "none") {
        const localX = pt.x - selection.x;
        const localY = pt.y - selection.y;
        if (activeTool === "text") {
          // CRITICAL: preventDefault stops the browser's default mousedown focus shift on the
          // non-focusable stage div from immediately blurring the newly mounted <input>!
          e.preventDefault();
          if (textInput && textInput.value.trim()) {
            const committedVal = textInput.value.trim();
            setAnnotations((prev) => [
              ...prev,
              {
                id: crypto.randomUUID(),
                type: "text",
                x: textInput.x,
                y: textInput.y,
                text: committedVal,
                color: activeColor,
                fontSize: getTextFontSize(strokeWidth),
              },
            ]);
            setRedoStack([]);
          }
          textCommittedRef.current = false;
          setTextInput({ x: localX, y: localY, value: "" });
          return;
        }
        const id = crypto.randomUUID();
        if (activeTool === "rect") {
          setDraftAnno({
            id,
            type: "rect",
            x: localX,
            y: localY,
            w: 0,
            h: 0,
            color: activeColor,
            strokeWidth,
          });
        } else if (activeTool === "arrow") {
          setDraftAnno({
            id,
            type: "arrow",
            x1: localX,
            y1: localY,
            x2: localX,
            y2: localY,
            color: activeColor,
            strokeWidth,
          });
        } else if (activeTool === "mosaic") {
          setDraftAnno({
            id,
            type: "mosaic",
            x: localX,
            y: localY,
            w: 0,
            h: 0,
            blockSize: getMosaicBlockSize(strokeWidth),
          });
        }
        return;
      }

      if (inside && activeTool === "none") {
        setOcrResult(null);
        setSelectedOcrIds(new Set());
        setTrResult(null);
        setComparingOriginal(false);
        setDragState({
          kind: "move",
          startX: pt.x,
          startY: pt.y,
          initial: { ...selection },
        });
        return;
      }
    }

    const clickedWin = !selection ? hoveredWinRef.current : null;
    clearOverlayState();
    setDragState({
      kind: "create",
      originX: pt.x,
      originY: pt.y,
      originRawX: rawPt.x,
      originRawY: rawPt.y,
      pendingWin: clickedWin,
    });
    setSelection({ x: pt.x, y: pt.y, w: 0, h: 0 });
  };

  const onStageMouseMove = (e: React.MouseEvent) => {
    cursorRef.current = { x: e.clientX, y: e.clientY };
    const rawPt = toCanvasCoordsRaw(e.clientX, e.clientY);
    const pt = { x: Math.round(rawPt.x), y: Math.round(rawPt.y) };
    const srcW = bgImgRef.current?.naturalWidth || session?.width || 0;
    const srcH = bgImgRef.current?.naturalHeight || session?.height || 0;

    if (
      imageReady &&
      settings.showMagnifier &&
      (!selection || dragState?.kind === "create" || dragState?.kind === "resize")
    ) {
      updateMagnifierDirect(e.clientX, e.clientY, pt.x, pt.y);
    }

    if (draftAnno && selection) {
      const localX = Math.max(0, Math.min(selection.w, pt.x - selection.x));
      const localY = Math.max(0, Math.min(selection.h, pt.y - selection.y));
      if (draftAnno.type === "rect" || draftAnno.type === "mosaic") {
        setDraftAnno({ ...draftAnno, w: localX - draftAnno.x, h: localY - draftAnno.y });
      } else if (draftAnno.type === "arrow") {
        setDraftAnno({ ...draftAnno, x2: localX, y2: localY });
      }
      return;
    }

    if (dragState && srcW > 0 && srcH > 0) {
      if (dragState.kind === "create") {
        // Compute width/height from unrounded deltas to eliminate ±1px double-rounding error
        const x = Math.max(0, Math.min(srcW, Math.round(Math.min(dragState.originRawX, rawPt.x))));
        const y = Math.max(0, Math.min(srcH, Math.round(Math.min(dragState.originRawY, rawPt.y))));
        const w = Math.min(srcW - x, Math.round(Math.abs(rawPt.x - dragState.originRawX)));
        const h = Math.min(srcH - y, Math.round(Math.abs(rawPt.y - dragState.originRawY)));
        setSelection({ x, y, w, h });
      } else if (dragState.kind === "move") {
        const dx = pt.x - dragState.startX;
        const dy = pt.y - dragState.startY;
        const nx = Math.max(0, Math.min(srcW - dragState.initial.w, dragState.initial.x + dx));
        const ny = Math.max(0, Math.min(srcH - dragState.initial.h, dragState.initial.y + dy));
        setSelection({ ...dragState.initial, x: nx, y: ny });
      } else if (dragState.kind === "resize") {
        const { handle, initial } = dragState;
        let left = initial.x;
        let top = initial.y;
        let right = initial.x + initial.w;
        let bottom = initial.y + initial.h;

        if (handle.includes("w")) left = Math.min(right - 8, Math.max(0, pt.x));
        if (handle.includes("e")) right = Math.max(left + 8, Math.min(srcW, pt.x));
        if (handle.includes("n")) top = Math.min(bottom - 8, Math.max(0, pt.y));
        if (handle.includes("s")) bottom = Math.max(top + 8, Math.min(srcH, pt.y));

        setSelection({ x: left, y: top, w: right - left, h: bottom - top });
      }
      return;
    }

    if (!selection && session && settings.smartWindowDetect) {
      const hit = findDetectedWindowAt(session.windows, pt.x, pt.y, preferParentWinRef.current);
      const nextTarget = hit?.target ?? null;
      const prev = hoveredWinRef.current;
      if (
        prev?.hwnd !== nextTarget?.hwnd ||
        prev?.x !== nextTarget?.x ||
        prev?.y !== nextTarget?.y ||
        prev?.width !== nextTarget?.width ||
        prev?.height !== nextTarget?.height
      ) {
        hoveredWinRef.current = nextTarget;
        hoveredParentRef.current = hit?.parent ?? null;
        setHoveredWin(nextTarget);
      }
    } else if (!settings.smartWindowDetect && hoveredWinRef.current) {
      hoveredWinRef.current = null;
      hoveredParentRef.current = null;
      setHoveredWin(null);
    }
  };

  const onStageMouseUp = useCallback(() => {
    if (draftAnno) {
      const valid =
        (draftAnno.type === "arrow" &&
          Math.hypot(draftAnno.x2 - draftAnno.x1, draftAnno.y2 - draftAnno.y1) > 6) ||
        ((draftAnno.type === "rect" || draftAnno.type === "mosaic") &&
          Math.abs(draftAnno.w) > 4 &&
          Math.abs(draftAnno.h) > 4);
      if (valid) {
        setAnnotations((prev) => [...prev, draftAnno]);
        setRedoStack([]);
      }
      setDraftAnno(null);
      return;
    }

    if (dragState) {
      const wasCreate = dragState.kind === "create";
      const pendingWin = dragState.kind === "create" ? dragState.pendingWin : null;
      setDragState(null);
      let finalSel = selection;
      if (wasCreate && selection && selection.w < 6 && selection.h < 6) {
        if (pendingWin) {
          finalSel = {
            x: pendingWin.x,
            y: pendingWin.y,
            w: pendingWin.width,
            h: pendingWin.height,
          };
          setSelection(finalSel);
        } else {
          finalSel = null;
          setSelection(null);
        }
      }
      if (wasCreate && finalSel && finalSel.w >= 8 && finalSel.h >= 8) {
        if (session?.mode === "ocr") {
          void triggerOcrForSelection(finalSel);
        } else if (session?.mode === "translate") {
          void triggerTranslateForSelection({ selOverride: finalSel, forceRun: true });
        }
      }
    }
  }, [draftAnno, dragState, selection, session, triggerOcrForSelection, triggerTranslateForSelection]);

  useEffect(() => {
    if (!dragState && !draftAnno) return;
    const onWinUp = () => onStageMouseUp();
    window.addEventListener("mouseup", onWinUp);
    return () => window.removeEventListener("mouseup", onWinUp);
  }, [dragState, draftAnno, onStageMouseUp]);

  const commitTextAnnotation = () => {
    if (textCommittedRef.current) return;
    textCommittedRef.current = true;
    if (textInput && textInput.value.trim()) {
      setAnnotations((prev) => [
        ...prev,
        {
          id: crypto.randomUUID(),
          type: "text",
          x: textInput.x,
          y: textInput.y,
          text: textInput.value.trim(),
          color: activeColor,
          fontSize: getTextFontSize(strokeWidth),
        },
      ]);
      setRedoStack([]);
    }
    setTextInput(null);
  };

  const activeRect = selection && selection.w > 2 && selection.h > 2 ? toCssRect(selection) : null;
  const detectRect =
    !activeRect && hoveredWin
      ? toCssRect({
          x: hoveredWin.x,
          y: hoveredWin.y,
          w: hoveredWin.width,
          h: hoveredWin.height,
        })
      : null;

  const showMagnifier =
    settings.showMagnifier &&
    imageReady &&
    (!activeRect || dragState?.kind === "create" || dragState?.kind === "resize");

  // Smart viewport-clamped toolbar placement: anchor MAIN bar at a fixed Y independent of activeTool
  // so toggling annotation tools NEVER shifts the main toolbar underneath the cursor!
  const toolbarEstW = 560;
  const mainToolbarH = 44;
  const subBarH = 44;
  let tbLeft = 8;
  let tbTop = 8;
  let subBarAbove = false;
  if (activeRect) {
    tbLeft = Math.max(8, Math.min(viewport.w - toolbarEstW - 8, activeRect.x + activeRect.w - toolbarEstW));
    const spaceBelow = viewport.h - (activeRect.y + activeRect.h);
    const spaceAbove = activeRect.y;
    if (spaceBelow >= mainToolbarH + 12) {
      tbTop = activeRect.y + activeRect.h + 8;
      subBarAbove = viewport.h - (tbTop + mainToolbarH) < subBarH + 10;
    } else if (spaceAbove >= mainToolbarH + 12) {
      tbTop = activeRect.y - mainToolbarH - 8;
      subBarAbove = tbTop >= subBarH + 10;
    } else {
      tbTop = Math.max(8, activeRect.y + activeRect.h - mainToolbarH - 10);
      subBarAbove = true;
    }
  }

  return (
    <div
      className="relative h-screen w-screen overflow-hidden cursor-crosshair select-none bg-transparent"
      onMouseDown={onStageMouseDown}
      onMouseMove={onStageMouseMove}
      onMouseUp={onStageMouseUp}
      onContextMenu={(e) => e.preventDefault()}
    >
      <img
        ref={bgImgRef}
        alt=""
        crossOrigin="anonymous"
        draggable={false}
        className="block h-full w-full"
      />

      {/* Lightweight GPU-composited scrims (fade in smoothly right after atomic uncloak) */}
      {!activeRect && !detectRect && (
        <div
          className="pointer-events-none fixed inset-0 z-10 bg-black/38 transition-opacity duration-110 ease-out"
          style={{ opacity: scrimRevealed ? 1 : 0 }}
        />
      )}
      {!activeRect && detectRect && (
        <HoleScrim rect={detectRect} bgClass="bg-black/38" visible={scrimRevealed} />
      )}
      {activeRect && <HoleScrim rect={activeRect} bgClass="bg-black/50" visible={true} />}

      {/* Smart Window Detection Highlight */}
      {detectRect && (
        <div
          style={{
            left: detectRect.x,
            top: detectRect.y,
            width: detectRect.w,
            height: detectRect.h,
            opacity: scrimRevealed ? 1 : 0,
          }}
          className="pointer-events-none fixed z-20 border-2 border-[#38BDF8] shadow-[inset_0_0_0_1px_rgba(56,189,248,0.45)] transition-opacity duration-110 ease-out"
        >
          <div
            className="mono absolute flex items-center gap-1.5 rounded-[6px] border border-[#38BDF8]/50 bg-[#101218]/92 px-2.5 py-1 text-[11.5px] text-[#F4F4F6] shadow-lg"
            style={{
              left: detectRect.x < 8 ? 10 : 0,
              top: detectRect.y < 38 ? 10 : -32,
            }}
          >
            <Icon name="appWindow" size={13} className="text-[#60CDFF]" />
            <span className="max-w-[260px] truncate">{hoveredWin?.title}</span>
            <span className="opacity-45">·</span>
            <span>
              {hoveredWin?.width} × {hoveredWin?.height}
            </span>
          </div>
        </div>
      )}

      {/* Selection Box with Working 8-Handle Resize & Body Drag */}
      {activeRect && selection && (
        <div
          style={{
            left: activeRect.x,
            top: activeRect.y,
            width: activeRect.w,
            height: activeRect.h,
            cursor: activeTool !== "none" ? "crosshair" : "move",
          }}
          className="absolute z-20 border-[1.5px] border-[#38BDF8]"
        >
          {/* Interactive 8 Resize Handles */}
          {HANDLES.map((h) => (
            <div
              key={h.id}
              data-capture-ui
              onMouseDown={(e) => startResize(h.id, e)}
              style={{ cursor: h.cursor }}
              className={`absolute z-30 h-2.5 w-2.5 rounded-[2px] border-[1.5px] border-[#0067C0] bg-white shadow-sm ${h.cls}`}
            />
          ))}

          {/* Top-Left Dimension Pill */}
          <div
            style={{ top: activeRect.y < 30 ? 6 : -28 }}
            className="mono pointer-events-none absolute left-0 flex h-6 items-center gap-2 rounded-[6px] border border-white/15 bg-[#121216]/90 px-2.5 text-[11.5px] text-[#F4F4F6] shadow-md"
          >
            <span>
              {Math.round(selection.w)} × {Math.round(selection.h)}
            </span>
          </div>

          {/* WeChat-Style In-Place Overlay Translation */}
          {trResult && (
            <InPlaceTranslateView
              result={trResult}
              visible={!comparingOriginal}
              sourceCanvas={bgImgRef.current}
              selection={selection}
              sweepKey={sweepKey}
            />
          )}

          <AnnotationCanvas
            selection={selection}
            annotations={annotations}
            draft={draftAnno}
            sourceCanvas={bgImgRef.current}
          />

          {/* Floating In-Place Translation Control Strip */}
          {(trLoading || trResult) && !ocrResult && (
            <div
              data-capture-ui
              style={{
                top: activeRect.y < 44 ? 8 : -40,
                right: 0,
                background: "var(--bg-acrylic-strong)",
                borderColor: "var(--border-2)",
                boxShadow: "var(--shadow-flyout)",
              }}
              className="animate-fly-in absolute z-45 flex items-center gap-1.5 rounded-[9px] border px-2 py-1 text-[11.5px] whitespace-nowrap backdrop-blur-2xl"
            >
              {trLoading ? (
                <div className="flex items-center gap-2 px-1">
                  <span className="flex items-center gap-1.5 text-[var(--accent)]">
                    <Icon name="refreshCw" size={12} className="animate-spin" />
                    <span>
                      {settings.language === "zh-CN"
                        ? `正在识别并原位翻译… (${trElapsedSec.toFixed(1)}s)`
                        : `Translating in-place… (${trElapsedSec.toFixed(1)}s)`}
                    </span>
                  </span>
                  <button
                    type="button"
                    onClick={cancelTranslate}
                    className="cursor-pointer rounded-[5px] border px-2 py-0.5 text-[11px] font-medium text-[var(--fg-primary)] transition hover:bg-[var(--danger-soft)] hover:text-[var(--danger)]"
                    style={{ borderColor: "var(--border-2)" }}
                  >
                    {settings.language === "zh-CN" ? "取消" : "Cancel"}
                  </button>
                </div>
              ) : (
                trResult && (
                  <>
                    <select
                      value={targetLang}
                      onChange={(e) => {
                        const next = e.target.value;
                        setTargetLang(next);
                        void triggerTranslateForSelection({ langOverride: next, forceRun: true });
                      }}
                      className="h-6 cursor-pointer rounded-[5px] border px-1.5 text-[11px]"
                      style={{
                        background: "var(--bg-subtle)",
                        borderColor: "var(--border-2)",
                        color: "var(--fg-primary)",
                      }}
                    >
                      <option value="auto">
                        {settings.language === "zh-CN"
                          ? `自动 (${trResult.sourceLang} → ${trResult.targetLang})`
                          : `Auto (${trResult.sourceLang} → ${trResult.targetLang})`}
                      </option>
                      <option value="zh-CN">简体中文</option>
                      <option value="en">English</option>
                      <option value="ja">日本語</option>
                      <option value="ko">한국어</option>
                    </select>
                    <span
                      className="mono rounded-full border px-2 py-0.5 text-[10.5px] font-medium"
                      style={{
                        background: "var(--accent-soft)",
                        color: "var(--accent)",
                        borderColor: "var(--accent-border)",
                      }}
                    >
                      {trResult.providerUsed} · {trResult.elapsedMs}ms
                    </span>
                    <div className="h-3.5 w-px bg-[var(--border-2)]" />
                    <button
                      onClick={() => {
                        setComparingOriginal((v) => {
                          const next = !v;
                          if (!next) setSweepKey((k) => k + 1);
                          return next;
                        });
                      }}
                      className={`flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 font-medium transition ${
                        comparingOriginal
                          ? "bg-[var(--accent-solid)] text-[var(--accent-on-solid)]"
                          : "hover:bg-[var(--bg-subtle-hover)]"
                      }`}
                    >
                      <Icon name="compare" size={12} />
                      <span>
                        {comparingOriginal
                          ? settings.language === "zh-CN"
                            ? "返回译图"
                            : "Translated"
                          : settings.language === "zh-CN"
                          ? "对比原图"
                          : "Original"}
                      </span>
                    </button>
                    <button
                      onClick={() => {
                        setOcrResult(trResult.ocr);
                        setSelectedOcrIds(new Set());
                      }}
                      className="flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 font-medium hover:bg-[var(--bg-subtle-hover)]"
                    >
                      <Icon name="textSelect" size={12} />
                      <span>{settings.language === "zh-CN" ? "选字" : "Select"}</span>
                    </button>
                  </>
                )
              )}
            </div>
          )}

          {/* WeChat-Style In-Place Selectable OCR Overlay */}
          {ocrResult && (
            <OcrSelectableLayer
              result={ocrResult}
              selectedIds={selectedOcrIds}
              onChangeSelected={setSelectedOcrIds}
              onQuickCopyLine={(line) => void handleQuickCopyLine(line)}
            />
          )}

          {/* Contextual OCR Status & Copy Pill above Selection */}
          {(ocrLoading || ocrResult) && (
            <div
              data-capture-ui
              style={{
                top: activeRect.y < 44 ? 8 : -38,
                right: 0,
                background: "var(--bg-acrylic-strong)",
                borderColor: "var(--border-2)",
                boxShadow: "var(--shadow-flyout)",
              }}
              className="animate-fly-in absolute z-45 flex items-center gap-2 rounded-[9px] border px-2.5 py-1 text-[11.5px] whitespace-nowrap backdrop-blur-2xl"
            >
              {ocrLoading ? (
                <span className="flex items-center gap-1.5 text-[var(--accent)]">
                  <Icon name="refreshCw" size={12} className="animate-spin" />
                  <span>{settings.language === "zh-CN" ? "离线 OCR 识别中..." : "Running offline OCR..."}</span>
                </span>
              ) : (
                ocrResult && (
                  <>
                    <span
                      className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[10.5px] font-semibold"
                      style={{
                        background: "var(--success-soft)",
                        color: "var(--success)",
                        borderColor: "var(--success-border)",
                      }}
                    >
                      ● {ocrResult.engineUsed || "PaddleOCR"} · {ocrResult.elapsedMs}ms
                    </span>
                    {ocrResult.fallbackNotice && (
                      <span
                        title={ocrResult.fallbackNotice}
                        className="inline-flex items-center rounded-full border px-2 py-0.5 text-[10.5px] font-semibold"
                        style={{
                          background: "var(--warning-soft)",
                          color: "var(--warning)",
                          borderColor: "var(--warning-border)",
                        }}
                      >
                        {settings.language === "zh-CN" ? "已降级 PaddleOCR" : "Fallback: PaddleOCR"}
                      </span>
                    )}
                    <span className="text-[var(--fg-secondary)]">
                      {settings.language === "zh-CN"
                        ? `已选 ${selectedOcrIds.size} / ${ocrResult.rawLines.length} 处`
                        : `${selectedOcrIds.size} / ${ocrResult.rawLines.length} selected`}
                    </span>
                    <div className="h-3.5 w-px bg-[var(--border-2)]" />
                    <button
                      disabled={selectedOcrIds.size === 0}
                      onClick={() => void copyOcrLines(false)}
                      className="cursor-pointer rounded-[5px] bg-[var(--accent-soft)] px-2 py-0.5 font-medium text-[var(--accent)] transition hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-40"
                    >
                      {settings.language === "zh-CN" ? "复制选中" : "Copy Selected"}
                    </button>
                    <button
                      disabled={ocrResult.rawLines.length === 0}
                      onClick={() => void copyOcrLines(true)}
                      className="cursor-pointer rounded-[5px] px-2 py-0.5 font-medium text-[var(--fg-primary)] hover:bg-[var(--bg-subtle-hover)] disabled:opacity-40"
                    >
                      {settings.language === "zh-CN" ? "复制全部" : "Copy All"}
                    </button>
                    <button
                      onClick={() => {
                        setOcrResult(null);
                        setSelectedOcrIds(new Set());
                      }}
                      className="cursor-pointer rounded-[5px] p-1 text-[var(--fg-secondary)] hover:bg-[var(--bg-subtle-hover)]"
                    >
                      <Icon name="x" size={12} />
                    </button>
                  </>
                )
              )}
            </div>
          )}

          {textInput && (
            <input
              ref={textInputRef}
              data-capture-ui
              autoFocus
              value={textInput.value}
              onMouseDown={(e) => e.stopPropagation()}
              onChange={(e) => setTextInput({ ...textInput, value: e.target.value })}
              onKeyDown={(e) => {
                e.stopPropagation();
                if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                if (e.key === "Enter") {
                  e.preventDefault();
                  commitTextAnnotation();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  textCommittedRef.current = true;
                  setTextInput(null);
                }
              }}
              onBlur={commitTextAnnotation}
              style={{
                left: Math.max(
                  2,
                  Math.min(
                    Math.max(2, activeRect.w - 150),
                    (textInput.x / Math.max(1, selection.w)) * activeRect.w
                  )
                ),
                top: Math.max(
                  2,
                  Math.min(
                    Math.max(2, activeRect.h - 32),
                    (textInput.y / Math.max(1, selection.h)) * activeRect.h
                  )
                ),
                color: activeColor,
                fontSize: Math.max(
                  12,
                  Math.round(
                    (getTextFontSize(strokeWidth) * activeRect.h) / Math.max(1, selection.h)
                  )
                ),
                lineHeight: 1.2,
              }}
              className="absolute z-40 min-w-[140px] rounded border border-[#38BDF8] bg-black/75 px-2 py-0.5 font-semibold shadow-lg outline-none select-text"
              placeholder={settings.language === "zh-CN" ? "输入标注文字，Enter 确认..." : "Type text, Enter to confirm..."}
            />
          )}
        </div>
      )}

      {/* Viewport-Clamped Floating Fluent Toolbar (main bar position stays 100% stable across tool switches) */}
      {activeRect && !dragState && (
        <div
          data-capture-ui
          style={{ left: tbLeft, top: tbTop }}
          className="animate-fly-in fixed z-45"
        >
          {activeTool !== "none" && (
            <div
              className={`absolute right-0 flex items-center gap-2 rounded-[9px] border px-2.5 py-1.5 whitespace-nowrap backdrop-blur-2xl ${
                subBarAbove ? "bottom-[calc(100%+6px)]" : "top-[calc(100%+6px)]"
              }`}
              style={{
                background: "var(--bg-acrylic-strong)",
                borderColor: "var(--border-2)",
                boxShadow: "var(--shadow-flyout)",
              }}
            >
              {STROKES.map((s, idx) => (
                <button
                  key={s}
                  type="button"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => setStrokeWidth(s)}
                  title={
                    activeTool === "mosaic"
                      ? ["14px", "20px", "28px"][idx]
                      : activeTool === "text"
                      ? ["18px", "24px", "34px"][idx]
                      : `${s}px`
                  }
                  className={`flex h-6 min-w-6 cursor-pointer items-center justify-center rounded-[6px] px-1 text-[11px] font-semibold ${
                    strokeWidth === s
                      ? "border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                      : "text-[var(--fg-secondary)] hover:bg-[var(--bg-subtle-hover)]"
                  }`}
                >
                  {activeTool === "text" || activeTool === "mosaic" ? (
                    <span>{["S", "M", "L"][idx]}</span>
                  ) : (
                    <span
                      style={{
                        width: s + 3,
                        height: s + 3,
                        background: strokeWidth === s ? "var(--accent)" : "var(--fg-primary)",
                      }}
                      className="block rounded-full"
                    />
                  )}
                </button>
              ))}
              {activeTool !== "mosaic" && (
                <>
                  <div className="mx-0.5 h-4 w-px bg-[var(--border-2)]" />
                  {PALETTE.map((c) => (
                    <button
                      key={c}
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => setActiveColor(c)}
                      style={{
                        background: c,
                        boxShadow:
                          activeColor === c
                            ? "0 0 0 2px var(--bg-acrylic-strong), 0 0 0 3.5px var(--accent)"
                            : undefined,
                      }}
                      className="h-4 w-4 cursor-pointer rounded-full border border-black/20 transition-transform hover:scale-110"
                    />
                  ))}
                </>
              )}
              <div className="mx-0.5 h-4 w-px bg-[var(--border-2)]" />
              <span className="text-[11px] text-[var(--fg-secondary)]">{t("vectorHint")}</span>
            </div>
          )}

          <div
            className="flex items-center gap-0.5 rounded-[10px] border px-1.5 py-1 backdrop-blur-2xl"
            style={{
              background: "var(--bg-acrylic-strong)",
              borderColor: "var(--border-2)",
              boxShadow: "var(--shadow-flyout), inset 0 1px 0 var(--border-specular)",
            }}
          >
            <ToolBtn
              active={activeTool === "rect"}
              title={t("tipRect")}
              onClick={() => setActiveTool((v) => (v === "rect" ? "none" : "rect"))}
            >
              <Icon name="square" />
            </ToolBtn>
            <ToolBtn
              active={activeTool === "arrow"}
              title={t("tipArrow")}
              onClick={() => setActiveTool((v) => (v === "arrow" ? "none" : "arrow"))}
            >
              <Icon name="arrowUpRight" />
            </ToolBtn>
            <ToolBtn
              active={activeTool === "mosaic"}
              title={t("tipMosaic")}
              onClick={() => setActiveTool((v) => (v === "mosaic" ? "none" : "mosaic"))}
            >
              <Icon name="grid" />
            </ToolBtn>
            <ToolBtn
              active={activeTool === "text"}
              title={t("tipText")}
              onClick={() => setActiveTool((v) => (v === "text" ? "none" : "text"))}
            >
              <Icon name="type" />
            </ToolBtn>
            <ToolBtn title={t("tipUndo")} disabled={annotations.length === 0} onClick={handleUndo}>
              <Icon name="undo" size={14} />
            </ToolBtn>
            <ToolBtn title={t("tipRedo")} disabled={redoStack.length === 0} onClick={handleRedo}>
              <Icon name="redo" size={14} />
            </ToolBtn>

            <div className="mx-1 h-4 w-px bg-[var(--border-2)]" />

            <ToolBtn
              pill
              active={Boolean(ocrResult) || ocrLoading}
              title={t("tipOcr")}
              onClick={() => void triggerOcrForSelection()}
            >
              <Icon name="textSelect" size={14} />
              <span>{ocrLoading ? "..." : "OCR"}</span>
            </ToolBtn>
            <ToolBtn
              pill
              active={Boolean(trResult) || trLoading}
              title={t("tipTranslate")}
              onClick={() => void triggerTranslateForSelection()}
            >
              <Icon name="languages" size={14} />
              <span>{trLoading ? "..." : t("btnTranslate")}</span>
            </ToolBtn>

            <div className="mx-1 h-4 w-px bg-[var(--border-2)]" />

            <ToolBtn title={t("tipPin")} onClick={() => void handlePin()}>
              <Icon name="pin" size={14} />
              <span>{t("btnPin")}</span>
            </ToolBtn>
            <ToolBtn title={t("tipSave")} onClick={() => void handleSave()}>
              <Icon name="save" size={14} />
            </ToolBtn>
            <ToolBtn danger title={t("tipClose")} onClick={() => void dismissCapture()}>
              <Icon name="x" size={14} />
            </ToolBtn>
            <button
              title={t("tipCopy")}
              onClick={() => void handleCopy()}
              className="ml-0.5 flex h-8 cursor-pointer items-center gap-1.5 rounded-[6px] bg-[#0F7B0F] px-3 text-[12px] font-semibold text-white transition hover:bg-[#139113]"
            >
              <Icon name="check" size={14} />
              <span>{t("btnCopy")}</span>
            </button>
          </div>
        </div>
      )}

      {/* Pixel Magnifier Loupe (positioned via GPU transform without React state updates) */}
      <div
        ref={magBoxRef}
        style={{
          left: 0,
          top: 0,
          transform: "translate3d(-9999px, -9999px, 0)",
          visibility: showMagnifier ? "visible" : "hidden",
        }}
        className="pointer-events-none fixed z-50 w-[140px] overflow-hidden rounded-[10px] border border-white/15 bg-[#141418]/95 shadow-2xl will-change-transform"
      >
        <div className="relative h-[88px] w-[140px]">
          <canvas ref={magCanvasRef} width={140} height={88} className="block h-full w-full" />
          <div className="absolute left-1/2 top-1/2 h-3.5 w-3.5 -translate-x-1/2 -translate-y-1/2 border-2 border-[#60CDFF] shadow-[0_0_0_1px_rgba(0,0,0,0.8)]" />
        </div>
        <div className="mono flex flex-col gap-0.5 px-2 py-1.5 text-[10.5px] text-[#F4F4F6]">
          <div className="flex justify-between">
            <span className="opacity-60">POS</span>
            <span ref={magPosRef}>0, 0</span>
          </div>
          <div className="flex items-center justify-between">
            <span className="flex items-center gap-1">
              <i
                ref={magSwatchRef}
                style={{ background: "#000000" }}
                className="inline-block h-2.5 w-2.5 rounded-[2px] border border-white/40"
              />
              {showRgb ? "RGB" : "HEX"}
            </span>
            <span ref={magColorRef}>#000000</span>
          </div>
          <div className="text-[9.5px] text-[#94A3B8]">{t("magHint")}</div>
        </div>
      </div>

      {toast && (
        <div className="fixed bottom-12 left-1/2 z-60 -translate-x-1/2 rounded-full border border-white/15 bg-[#121216]/94 px-4 py-1.5 text-[12.5px] text-[#F4F4F6] shadow-xl backdrop-blur-md">
          {toast}
        </div>
      )}
    </div>
  );
};

interface ToolBtnProps {
  children: React.ReactNode;
  active?: boolean;
  pill?: boolean;
  danger?: boolean;
  disabled?: boolean;
  title?: string;
  onClick: () => void;
}

const ToolBtn: React.FC<ToolBtnProps> = ({
  children,
  active,
  pill,
  danger,
  disabled,
  title,
  onClick,
}) => (
  <button
    title={title}
    disabled={disabled}
    onClick={onClick}
    className={`flex h-8 min-w-8 cursor-pointer items-center justify-center gap-1.5 rounded-[6px] px-2 text-[12px] font-medium transition active:scale-95 disabled:cursor-not-allowed disabled:opacity-35 ${
      active
        ? "bg-[var(--accent-soft)] text-[var(--accent)]"
        : pill
        ? "border border-[var(--border-1)] bg-[var(--bg-subtle)] text-[var(--fg-primary)] hover:border-[var(--accent-border)] hover:text-[var(--accent)]"
        : danger
        ? "text-[var(--fg-primary)] hover:bg-[var(--danger-soft)] hover:text-[var(--danger)]"
        : "text-[var(--fg-primary)] hover:bg-[var(--bg-subtle-hover)]"
    }`}
  >
    {children}
  </button>
);
