import React, { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Icon } from "@/components/Icons";
import {
  AnnotationCanvas,
  exportSelectionPng,
  TEXT_BOX_PAD_X,
  TEXT_BOX_PAD_Y,
  TEXT_FONT_FAMILY,
  TEXT_LINE_HEIGHT,
  type CaptureImageSource,
} from "@/components/AnnotationCanvas";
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
  notifyCaptureOverlayMounted,
  notifyCapturePrewarmDone,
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
  MosaicMode,
  MosaicStyle,
  OcrLine,
  OcrResult,
  SelectionRect,
  TextAnnotation,
  VectorAnnotation,
} from "@/types";

const PALETTE = ["#D92B3A", "#F7630C", "#EAB308", "#0F7B0F", "#0067C0", "#111827", "#FFFFFF"];
const MOSAIC_SOLID_COLORS = ["#111827", "#475569", "#FFFFFF", "#D92B3A", "#0067C0"];
const STROKES = [2, 3, 5];
const TEXT_FONT_SIZES = [16, 22, 30, 42] as const;
const MOSAIC_LEVELS = [
  { level: 1, block: 6, key: "mosaicLevel1" },
  { level: 2, block: 10, key: "mosaicLevel2" },
  { level: 3, block: 16, key: "mosaicLevel3" },
  { level: 4, block: 24, key: "mosaicLevel4" },
] as const;
const MOSAIC_BRUSH_MIN = 6;
const MOSAIC_BRUSH_MAX = 48;

type TextResizeHandle = "nw" | "n" | "w" | "sw" | "s" | "se" | "e";

interface ActiveTextBox {
  id: string | null;
  focusKey: number;
  x: number;
  y: number;
  width: number;
  height: number;
  value: string;
  color: string;
  fontSize: number;
}

type TextBoxDragState =
  | {
      kind: "move";
      startX: number;
      startY: number;
      initial: { x: number; y: number; width: number; height: number };
    }
  | {
      kind: "resize";
      handle: TextResizeHandle;
      startX: number;
      startY: number;
      initial: { x: number; y: number; width: number; height: number };
    };

const TEXT_RESIZE_HANDLES: Array<{ id: TextResizeHandle; cls: string; cursor: string }> = [
  { id: "nw", cls: "-top-1 -left-1", cursor: "nwse-resize" },
  { id: "n", cls: "-top-1 left-1/2 -translate-x-1/2", cursor: "ns-resize" },
  { id: "e", cls: "top-1/2 -right-1 -translate-y-1/2", cursor: "ew-resize" },
  { id: "se", cls: "-bottom-1 -right-1", cursor: "nwse-resize" },
  { id: "s", cls: "-bottom-1 left-1/2 -translate-x-1/2", cursor: "ns-resize" },
  { id: "sw", cls: "-bottom-1 -left-1", cursor: "nesw-resize" },
  { id: "w", cls: "top-1/2 -left-1 -translate-y-1/2", cursor: "ew-resize" },
];

function buildEffectiveAnnotations(
  base: VectorAnnotation[],
  box: ActiveTextBox | null
): VectorAnnotation[] {
  if (!box) return base;
  const trimmed = box.value.trimEnd();
  if (!trimmed.trim()) {
    return box.id ? base.filter((a) => a.id !== box.id) : base;
  }
  const nextItem: TextAnnotation = {
    id: box.id ?? crypto.randomUUID(),
    type: "text",
    x: box.x,
    y: box.y,
    width: box.width,
    height: box.height,
    text: trimmed,
    color: box.color,
    fontSize: box.fontSize,
  };
  if (box.id) {
    let found = false;
    const replaced = base.map((a) => {
      if (a.id === box.id) {
        found = true;
        return nextItem;
      }
      return a;
    });
    return found ? replaced : [...base, nextItem];
  }
  return [...base, nextItem];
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

interface WebView2SharedBufferEvent extends Event {
  getBuffer(): ArrayBuffer;
  additionalData?: {
    kind?: string;
    gen?: number;
    byteLength?: number;
  };
}

interface ChromeWebViewApi {
  addEventListener(
    type: "sharedbufferreceived",
    listener: (e: WebView2SharedBufferEvent) => void
  ): void;
  removeEventListener(
    type: "sharedbufferreceived",
    listener: (e: WebView2SharedBufferEvent) => void
  ): void;
  releaseBuffer?: (buf: ArrayBuffer) => void;
}

function getChromeWebView(): ChromeWebViewApi | null {
  const w = window as unknown as { chrome?: { webview?: ChromeWebViewApi } };
  return w.chrome?.webview ?? null;
}

interface BgWebGlState {
  gl: WebGLRenderingContext | WebGL2RenderingContext;
  tex: WebGLTexture;
  texW: number;
  texH: number;
}

function initBgWebGl(canvas: HTMLCanvasElement): BgWebGlState | null {
  const opts: WebGLContextAttributes = {
    alpha: true,
    antialias: false,
    depth: false,
    stencil: false,
    preserveDrawingBuffer: true,
    powerPreference: "high-performance",
  };
  const gl =
    (canvas.getContext("webgl2", opts) as WebGL2RenderingContext | null) ??
    (canvas.getContext("webgl", opts) as WebGLRenderingContext | null);
  if (!gl) return null;

  const vsSrc = `
    attribute vec2 a_pos;
    varying vec2 v_uv;
    void main() {
      v_uv = vec2((a_pos.x + 1.0) * 0.5, (1.0 - a_pos.y) * 0.5);
      gl_Position = vec4(a_pos, 0.0, 1.0);
    }
  `;
  const fsSrc = `
    precision mediump float;
    varying vec2 v_uv;
    uniform sampler2D u_tex;
    void main() {
      vec4 c = texture2D(u_tex, v_uv);
      gl_FragColor = vec4(c.b, c.g, c.r, 1.0);
    }
  `;

  const compile = (type: number, src: string): WebGLShader | null => {
    const sh = gl.createShader(type);
    if (!sh) return null;
    gl.shaderSource(sh, src);
    gl.compileShader(sh);
    if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
      gl.deleteShader(sh);
      return null;
    }
    return sh;
  };

  const vs = compile(gl.VERTEX_SHADER, vsSrc);
  const fs = compile(gl.FRAGMENT_SHADER, fsSrc);
  if (!vs || !fs) return null;

  const prog = gl.createProgram();
  if (!prog) return null;
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
    gl.deleteProgram(prog);
    return null;
  }

  gl.useProgram(prog);
  const vbo = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
  gl.bufferData(
    gl.ARRAY_BUFFER,
    new Float32Array([-1, 1, 1, 1, -1, -1, 1, -1]),
    gl.STATIC_DRAW
  );
  const loc = gl.getAttribLocation(prog, "a_pos");
  gl.enableVertexAttribArray(loc);
  gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);

  const tex = gl.createTexture();
  if (!tex) return null;
  gl.activeTexture(gl.TEXTURE0);
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
  gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, 0);

  return { gl, tex, texW: 0, texH: 0 };
}

function uploadAndDrawBgra(
  state: BgWebGlState,
  canvas: HTMLCanvasElement,
  width: number,
  height: number,
  pixels: Uint8Array | null
): void {
  const { gl, tex } = state;
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  gl.viewport(0, 0, width, height);
  gl.bindTexture(gl.TEXTURE_2D, tex);
  if (state.texW !== width || state.texH !== height) {
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    state.texW = width;
    state.texH = height;
  } else if (pixels) {
    gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, width, height, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
  }
  gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  gl.flush();
}

function getSourceDims(src: CaptureImageSource | null): { w: number; h: number } {
  if (!src) return { w: 0, h: 0 };
  if (src instanceof HTMLImageElement) {
    return { w: src.naturalWidth, h: src.naturalHeight };
  }
  return { w: src.width, h: src.height };
}

/**
 * 4 lightweight GPU-composited scrim strips surrounding a clear cutout rect.
 * Avoids the massive rasterization overhead of `box-shadow: 0 0 0 9999px` on 4K displays.
 */
const HoleScrim: React.FC<{ rect: SelectionRect; bgClass: string }> = ({ rect, bgClass }) => {
  const x = Math.max(0, rect.x);
  const y = Math.max(0, rect.y);
  const w = Math.max(0, rect.w);
  const h = Math.max(0, rect.h);
  return (
    <>
      <div
        className={`pointer-events-none fixed left-0 right-0 top-0 z-10 ${bgClass}`}
        style={{ height: y }}
      />
      <div
        className={`pointer-events-none fixed bottom-0 left-0 right-0 z-10 ${bgClass}`}
        style={{ top: y + h }}
      />
      <div
        className={`pointer-events-none fixed left-0 z-10 ${bgClass}`}
        style={{ top: y, height: h, width: x }}
      />
      <div
        className={`pointer-events-none fixed right-0 z-10 ${bgClass}`}
        style={{ top: y, height: h, left: x + w }}
      />
    </>
  );
};

export const CaptureOverlay: React.FC = () => {
  const { settings } = useSettingsStore();
  const t = useCallback((k: string) => translate(settings.language, k), [settings.language]);

  const bgCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const bgGlRef = useRef<BgWebGlState | null>(null);
  const bgImgRef = useRef<HTMLImageElement | null>(null);
  const renderModeRef = useRef<"canvas" | "img">("canvas");
  const [renderMode, setRenderMode] = useState<"canvas" | "img">("canvas");

  // Persistent zero-copy WebView2 SharedBuffer mapped from Rust
  const sharedBufRef = useRef<ArrayBuffer | null>(null);
  const sharedViewRef = useRef<Uint8Array | null>(null);
  const sharedGenRef = useRef<number>(0);
  const sharedBufDimsRef = useRef<{ w: number; h: number }>({ w: 0, h: 0 });
  const sharedWaitersRef = useRef<Array<{ gen: number; resolve: () => void }>>([]);

  const magCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const magPatchCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const magBoxRef = useRef<HTMLDivElement | null>(null);
  const magPosRef = useRef<HTMLSpanElement | null>(null);
  const magSwatchRef = useRef<HTMLElement | null>(null);
  const magColorRef = useRef<HTMLSpanElement | null>(null);

  const fallbackBlobUrlRef = useRef<string | null>(null);
  const loadSeqRef = useRef(0);
  const lastSessionIdRef = useRef<string | null>(null);
  const trSeqRef = useRef(0);
  const actionBusyRef = useRef(false);
  const textBoxSeqRef = useRef(0);
  const textInputRef = useRef<HTMLTextAreaElement | null>(null);
  const brushCursorRef = useRef<HTMLDivElement | null>(null);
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
  const [viewport, setViewport] = useState<{ w: number; h: number }>({
    w: typeof window !== "undefined" ? window.innerWidth : 1920,
    h: typeof window !== "undefined" ? window.innerHeight : 1080,
  });

  const getActiveCaptureSource = useCallback((): CaptureImageSource | null => {
    return renderModeRef.current === "canvas" ? bgCanvasRef.current : bgImgRef.current;
  }, []);

  // Selection, Move, Resize & Smart Window Detection
  const [hoveredWin, setHoveredWin] = useState<DetectedWindow | null>(null);
  const [selection, setSelection] = useState<SelectionRect | null>(null);
  const [dragState, setDragState] = useState<DragState | null>(null);

  // Magnifier display mode (only toggles on Shift keypress, never on mousemove)
  const [showRgb, setShowRgb] = useState(false);

  // Annotations & Tool Options
  const [activeTool, setActiveTool] = useState<AnnotationTool>("none");
  const [activeColor, setActiveColor] = useState("#D92B3A");
  const [strokeWidth, setStrokeWidth] = useState(3);
  const [textSizeIdx, setTextSizeIdx] = useState<number>(1);
  const [mosaicMode, setMosaicMode] = useState<MosaicMode>("rect");
  const [mosaicStyle, setMosaicStyle] = useState<MosaicStyle>("pixel");
  const [mosaicLevel, setMosaicLevel] = useState<number>(2);
  const [mosaicBrushSize, setMosaicBrushSize] = useState<number>(18);
  const [mosaicSolidColor, setMosaicSolidColor] = useState<string>("#111827");
  const [annotations, setAnnotations] = useState<VectorAnnotation[]>([]);
  const [redoStack, setRedoStack] = useState<VectorAnnotation[]>([]);
  const [draftAnno, setDraftAnno] = useState<VectorAnnotation | null>(null);
  const [activeTextBox, setActiveTextBox] = useState<ActiveTextBox | null>(null);
  const [textBoxDrag, setTextBoxDrag] = useState<TextBoxDragState | null>(null);

  const annotationsRef = useRef<VectorAnnotation[]>(annotations);
  annotationsRef.current = annotations;
  const activeTextBoxRef = useRef<ActiveTextBox | null>(activeTextBox);
  activeTextBoxRef.current = activeTextBox;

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

  const getDisplayScale = useCallback(() => {
    const src = getActiveCaptureSource();
    const dims = getSourceDims(src);
    const srcW = dims.w || session?.width || 0;
    if (src && srcW > 0) {
      const rect = src.getBoundingClientRect();
      if (rect.width > 0) {
        return Math.max(1, srcW / rect.width);
      }
    }
    return Math.max(1, session?.primaryScale ?? (typeof window !== "undefined" ? window.devicePixelRatio : 1));
  }, [getActiveCaptureSource, session]);

  const commitActiveTextBox = useCallback((): VectorAnnotation[] => {
    const current = activeTextBoxRef.current;
    if (!current) return annotationsRef.current;
    const next = buildEffectiveAnnotations(annotationsRef.current, current);
    annotationsRef.current = next;
    activeTextBoxRef.current = null;
    setAnnotations(next);
    if (current.value.trim().length > 0 || current.id !== null) {
      setRedoStack([]);
    }
    setActiveTextBox(null);
    setTextBoxDrag(null);
    return next;
  }, []);

  const deleteActiveTextBox = useCallback(() => {
    const current = activeTextBoxRef.current;
    if (!current) return;
    if (current.id) {
      const next = annotationsRef.current.filter((a) => a.id !== current.id);
      annotationsRef.current = next;
      setAnnotations(next);
      setRedoStack([]);
    }
    activeTextBoxRef.current = null;
    setActiveTextBox(null);
    setTextBoxDrag(null);
  }, []);

  const selectTool = useCallback(
    (next: AnnotationTool | ((prev: AnnotationTool) => AnnotationTool)) => {
      setActiveTool((prev) => {
        const resolved = typeof next === "function" ? next(prev) : next;
        if (prev === "text" && resolved !== "text" && activeTextBoxRef.current) {
          commitActiveTextBox();
        }
        return resolved;
      });
    },
    [commitActiveTextBox]
  );

  // Reliably focus the live text annotation box whenever created or switched
  useEffect(() => {
    if (!activeTextBox) return;
    const raf = requestAnimationFrame(() => {
      const el = textInputRef.current;
      if (el) {
        el.focus();
        const len = el.value.length;
        el.setSelectionRange(len, len);
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [activeTextBox?.focusKey]);

  // Hide brush cursor immediately when leaving brush mode
  useEffect(() => {
    if ((activeTool !== "mosaic" || mosaicMode !== "brush") && brushCursorRef.current) {
      brushCursorRef.current.style.opacity = "0";
    }
  }, [activeTool, mosaicMode]);

  // Auto-expand text box height when typing or increasing font size (never fights manual resize handles)
  useEffect(() => {
    const el = textInputRef.current;
    const current = activeTextBoxRef.current;
    if (!el || !current || !selection) return;
    if (el.scrollHeight > el.clientHeight + 1) {
      const src = getActiveCaptureSource();
      const dims = getSourceDims(src);
      const srcH = dims.h || session?.height || 0;
      const rectH = src?.getBoundingClientRect().height || 0;
      const scaleY = srcH > 0 && rectH > 0 ? srcH / rectH : 1;
      const neededH = Math.ceil(el.scrollHeight * scaleY) + 2;
      const maxH = Math.max(24, selection.h - current.y);
      const nextH = Math.min(maxH, Math.max(current.height, neededH));
      if (nextH > current.height + 1) {
        setActiveTextBox((prev) => (prev ? { ...prev, height: nextH } : null));
      }
    }
  }, [activeTextBox?.value, activeTextBox?.fontSize, selection, session, getActiveCaptureSource]);

  const clearOverlayState = useCallback(() => {
    hoveredWinRef.current = null;
    hoveredParentRef.current = null;
    preferParentWinRef.current = false;
    cursorRef.current = null;
    if (magBoxRef.current) {
      magBoxRef.current.style.transform = "translate3d(-9999px, -9999px, 0)";
    }
    if (brushCursorRef.current) {
      brushCursorRef.current.style.opacity = "0";
    }
    annotationsRef.current = [];
    activeTextBoxRef.current = null;
    setSelection(null);
    setHoveredWin(null);
    setDragState(null);
    setAnnotations([]);
    setRedoStack([]);
    setDraftAnno(null);
    setActiveTool("none");
    setActiveTextBox(null);
    setTextBoxDrag(null);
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

  const ensureBgWebGl = useCallback((): BgWebGlState | null => {
    if (bgGlRef.current) return bgGlRef.current;
    const canvas = bgCanvasRef.current;
    if (!canvas) return null;
    const created = initBgWebGl(canvas);
    bgGlRef.current = created;
    return created;
  }, []);

  const waitForSharedBufferGen = useCallback((expectedGen: number, timeoutMs: number): Promise<boolean> => {
    if (sharedGenRef.current === expectedGen && sharedViewRef.current) {
      return Promise.resolve(true);
    }
    return new Promise((resolve) => {
      let settled = false;
      const done = (ok: boolean) => {
        if (!settled) {
          settled = true;
          window.clearTimeout(timer);
          resolve(ok);
        }
      };
      const entry = {
        gen: expectedGen,
        resolve: () => done(true),
      };
      sharedWaitersRef.current.push(entry);
      const timer = window.setTimeout(() => {
        sharedWaitersRef.current = sharedWaitersRef.current.filter((w) => w !== entry);
        done(sharedGenRef.current === expectedGen && Boolean(sharedViewRef.current));
      }, timeoutMs);
    });
  }, []);

  const loadSessionImage = useCallback(
    async (meta: CaptureMetadata) => {
      if (lastSessionIdRef.current === meta.sessionId) return;
      lastSessionIdRef.current = meta.sessionId;
      const seq = ++loadSeqRef.current;
      actionBusyRef.current = false;
      revokeFallbackUrl();

      const applyInitialWindowHit = () => {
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
      };

      try {
        // Ultra-fast zero-copy path: WebView2 SharedBuffer + WebGL2 BGRA->RGBA shader (~3-6ms!)
        const neededBytes = meta.width * meta.height * 4;
        if (typeof meta.sharedBufferGen === "number" && meta.sharedBufferGen > 0) {
          const hasBuf = await waitForSharedBufferGen(meta.sharedBufferGen, 40);
          if (seq !== loadSeqRef.current) return;
          const view = sharedViewRef.current;
          const canvas = bgCanvasRef.current;
          const glState = ensureBgWebGl();
          if (hasBuf && view && view.byteLength >= neededBytes && canvas && glState) {
            const frameSlice =
              view.byteLength === neededBytes ? view : view.subarray(0, neededBytes);
            uploadAndDrawBgra(glState, canvas, meta.width, meta.height, frameSlice);
            // Ensure GPU texture upload and quad draw finish before awaiting compositor commit
            glState.gl.finish();
            sharedBufDimsRef.current = { w: meta.width, h: meta.height };
            flushSync(() => {
              clearOverlayState();
              if (renderModeRef.current !== "canvas") {
                renderModeRef.current = "canvas";
                setRenderMode("canvas");
              }
              setSession(meta);
              setImageReady(true);
              applyInitialWindowHit();
            });

            await waitForCommittedPaint();
            if (seq !== loadSeqRef.current) return;

            await notifyCaptureReady(meta.sessionId);
            return;
          }
        }

        // Fallback path: pintrans:// custom protocol or IPC binary BMP into <img>
        setSession(meta);
        clearOverlayState();
        setImageReady(false);
        if (renderModeRef.current !== "img") {
          renderModeRef.current = "img";
          setRenderMode("img");
        }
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

        const primaryUrl = getCaptureImageUrl(meta.sessionId);
        let ok = await decodeUrl(primaryUrl);
        if (seq !== loadSeqRef.current) return;

        if (!ok) {
          const bytes = await getCaptureImageBytes();
          if (seq !== loadSeqRef.current) return;
          const blob = new Blob([bytes.buffer as ArrayBuffer], { type: "image/bmp" });
          const blobUrl = URL.createObjectURL(blob);
          fallbackBlobUrlRef.current = blobUrl;
          ok = await decodeUrl(blobUrl);
          if (seq !== loadSeqRef.current) return;
        }

        if (!ok) {
          // Never uncloak an empty transparent fullscreen window that would invisibly eat clicks
          await dismissCapture();
          return;
        }

        setImageReady(true);
        applyInitialWindowHit();

        await waitForCommittedPaint();
        if (seq !== loadSeqRef.current) return;

        await notifyCaptureReady(meta.sessionId);
      } catch (err) {
        console.error("Failed to load capture image:", err);
        if (seq === loadSeqRef.current) {
          await dismissCapture();
        }
      }
    },
    [clearOverlayState, ensureBgWebGl, revokeFallbackUrl, waitForSharedBufferGen]
  );

  useEffect(() => {
    const onResize = () => {
      setViewport({ w: window.innerWidth, h: window.innerHeight });
    };
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // Listen to WebView2 SharedBuffer, capture:prewarm, capture:ready, and capture:clear events
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let unlistenPrewarm: (() => void) | undefined;
    let unlistenReady: (() => void) | undefined;
    let unlistenClear: (() => void) | undefined;
    const win = getCurrentWindow();

    const chromeWv = getChromeWebView();
    const onSharedBuffer = (e: WebView2SharedBufferEvent) => {
      const data = e.additionalData;
      if (data?.kind !== "capture-buffer") return;
      const nextBuf = e.getBuffer();
      const prevBuf = sharedBufRef.current;
      sharedBufRef.current = nextBuf;
      sharedViewRef.current = new Uint8Array(nextBuf);
      const gen = typeof data.gen === "number" ? data.gen : sharedGenRef.current + 1;
      sharedGenRef.current = gen;
      if (prevBuf && prevBuf !== nextBuf) {
        try {
          chromeWv?.releaseBuffer?.(prevBuf);
        } catch {
          // ignore
        }
      }
      if (sharedWaitersRef.current.length > 0) {
        const remaining: typeof sharedWaitersRef.current = [];
        for (const w of sharedWaitersRef.current) {
          if (w.gen === gen) w.resolve();
          else remaining.push(w);
        }
        sharedWaitersRef.current = remaining;
      }
    };
    chromeWv?.addEventListener("sharedbufferreceived", onSharedBuffer);

    (async () => {
      const fnPrewarm = await win.listen<{ width: number; height: number }>(
        "capture:prewarm",
        async (event) => {
          // Never overwrite an already-active capture session if user triggered capture during startup
          if (loadSeqRef.current > 0) return;
          const { width, height } = event.payload;
          const canvas = bgCanvasRef.current;
          const glState = ensureBgWebGl();
          if (canvas && glState && width > 0 && height > 0) {
            const needed = width * height * 4;
            const view = sharedViewRef.current;
            const initSlice =
              view && view.byteLength >= needed
                ? view.byteLength === needed
                  ? view
                  : view.subarray(0, needed)
                : null;
            // Warm BOTH texImage2D and texSubImage2D + ANGLE staging PBO + GPU draw pipeline
            uploadAndDrawBgra(glState, canvas, width, height, initSlice);
            if (initSlice) {
              uploadAndDrawBgra(glState, canvas, width, height, initSlice);
            }
            // Clear the prewarmed framebuffer back to 100% transparent so the idle swapchain
            // never holds a solid-black frame before the first real screenshot latches.
            glState.gl.clearColor(0, 0, 0, 0);
            glState.gl.clear(glState.gl.COLOR_BUFFER_BIT);
            glState.gl.finish();
          }
          await waitForCommittedPaint();
          if (loadSeqRef.current > 0) return;
          await notifyCapturePrewarmDone();
        }
      );
      if (disposed) {
        fnPrewarm();
        return;
      }
      unlistenPrewarm = fnPrewarm;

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
        lastSessionIdRef.current = null;
        actionBusyRef.current = false;
        setSession(null);
        clearOverlayState();
        setImageReady(false);
        revokeFallbackUrl();
        if (bgImgRef.current) {
          bgImgRef.current.removeAttribute("src");
        }
        if (bgGlRef.current) {
          const { gl } = bgGlRef.current;
          gl.clearColor(0, 0, 0, 0);
          gl.clear(gl.COLOR_BUFFER_BIT);
          gl.flush();
        }
      });
      if (disposed) {
        fnClear();
        return;
      }
      unlistenClear = fnClear;

      // Signal backend that listeners + SharedBuffer handler are attached so startup prewarm can run
      await notifyCaptureOverlayMounted();

      const existing = await getCaptureSession();
      if (!disposed && existing) {
        await loadSessionImage(existing);
      }
    })();

    return () => {
      disposed = true;
      chromeWv?.removeEventListener("sharedbufferreceived", onSharedBuffer);
      unlistenPrewarm?.();
      unlistenReady?.();
      unlistenClear?.();
      revokeFallbackUrl();
    };
  }, [loadSessionImage, clearOverlayState, ensureBgWebGl, revokeFallbackUrl]);

  const toCanvasCoordsRaw = useCallback(
    (clientX: number, clientY: number) => {
      const src = getActiveCaptureSource();
      const dims = getSourceDims(src);
      const srcW = dims.w || session?.width || 0;
      const srcH = dims.h || session?.height || 0;
      if (!src || srcW === 0 || srcH === 0) return { x: clientX, y: clientY };
      const rect = src.getBoundingClientRect();
      const scaleX = srcW / Math.max(1, rect.width);
      const scaleY = srcH / Math.max(1, rect.height);
      return {
        x: Math.max(0, Math.min(srcW, (clientX - rect.left) * scaleX)),
        y: Math.max(0, Math.min(srcH, (clientY - rect.top) * scaleY)),
      };
    },
    [getActiveCaptureSource, session]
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
      const src = getActiveCaptureSource();
      const dims = getSourceDims(src);
      const srcW = dims.w || session?.width || 0;
      const srcH = dims.h || session?.height || 0;
      if (!src || srcW === 0 || srcH === 0) return r;
      const rect = src.getBoundingClientRect();
      const scaleX = rect.width / Math.max(1, srcW);
      const scaleY = rect.height / Math.max(1, srcH);
      return {
        x: r.x * scaleX,
        y: r.y * scaleY,
        w: r.w * scaleX,
        h: r.h * scaleY,
      };
    },
    [getActiveCaptureSource, session]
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

      const mag = magCanvasRef.current;
      if (!mag) return;
      const mctx = mag.getContext("2d", { willReadFrequently: true });
      if (!mctx) return;

      const cols = 11;
      const rows = 7;
      const halfX = Math.floor(cols / 2);
      const halfY = Math.floor(rows / 2);

      let r = 0;
      let g = 0;
      let b = 0;

      // Fast path: sample directly from zero-copy BGRA SharedBuffer (zero GPU readback!)
      const sharedView = sharedViewRef.current;
      const { w: sw, h: sh } = sharedBufDimsRef.current;
      if (renderModeRef.current === "canvas" && sharedView && sw > 0 && sh > 0) {
        const sx = Math.max(0, Math.min(sw - 1, px));
        const sy = Math.max(0, Math.min(sh - 1, py));

        let patchCanvas = magPatchCanvasRef.current;
        if (!patchCanvas) {
          patchCanvas = document.createElement("canvas");
          patchCanvas.width = cols;
          patchCanvas.height = rows;
          magPatchCanvasRef.current = patchCanvas;
        }
        const pctx = patchCanvas.getContext("2d");
        if (!pctx) return;
        const patchData = pctx.createImageData(cols, rows);
        const dst = patchData.data;

        for (let row = 0; row < rows; row++) {
          const iy = sy - halfY + row;
          for (let col = 0; col < cols; col++) {
            const ix = sx - halfX + col;
            const dOff = (row * cols + col) * 4;
            if (ix >= 0 && ix < sw && iy >= 0 && iy < sh) {
              const sOff = (iy * sw + ix) * 4;
              dst[dOff] = sharedView[sOff + 2];
              dst[dOff + 1] = sharedView[sOff + 1];
              dst[dOff + 2] = sharedView[sOff];
              dst[dOff + 3] = 255;
            } else {
              dst[dOff] = 0;
              dst[dOff + 1] = 0;
              dst[dOff + 2] = 0;
              dst[dOff + 3] = 255;
            }
          }
        }
        pctx.putImageData(patchData, 0, 0);

        mctx.imageSmoothingEnabled = false;
        mctx.clearRect(0, 0, mag.width, mag.height);
        mctx.drawImage(patchCanvas, 0, 0, cols, rows, 0, 0, mag.width, mag.height);

        const cOff = (sy * sw + sx) * 4;
        b = sharedView[cOff];
        g = sharedView[cOff + 1];
        r = sharedView[cOff + 2];
      } else {
        const src = bgImgRef.current;
        if (!src || src.naturalWidth === 0 || !src.complete) return;
        const sx = Math.max(0, Math.min(src.naturalWidth - 1, px));
        const sy = Math.max(0, Math.min(src.naturalHeight - 1, py));

        mctx.imageSmoothingEnabled = false;
        mctx.clearRect(0, 0, mag.width, mag.height);
        mctx.drawImage(src, sx - halfX, sy - halfY, cols, rows, 0, 0, mag.width, mag.height);

        const centerPixel = mctx.getImageData(
          Math.floor(mag.width / 2),
          Math.floor(mag.height / 2),
          1,
          1
        ).data;
        r = centerPixel[0];
        g = centerPixel[1];
        b = centerPixel[2];
      }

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
    const src = getActiveCaptureSource();
    if (actionBusyRef.current || !src || !selection || selection.w < 2 || selection.h < 2) return;
    actionBusyRef.current = true;
    try {
      const effectiveAnnotations = commitActiveTextBox();
      const hasCustomLayers =
        effectiveAnnotations.length > 0 || (Boolean(trResult) && !comparingOriginal);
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
            ? await exportTranslatedSelectionPng(src, selection, trResult.blocks, effectiveAnnotations)
            : await exportSelectionPng(src, selection, effectiveAnnotations);
        await copyImageToClipboard(png);
        await dismissCapture();
      }
    } catch (err) {
      flashToast(`Copy failed: ${String(err)}`);
    } finally {
      actionBusyRef.current = false;
    }
  }, [selection, trResult, comparingOriginal, flashToast, commitActiveTextBox, getActiveCaptureSource]);

  const handlePin = useCallback(async () => {
    const src = getActiveCaptureSource();
    if (actionBusyRef.current || !src || !selection || !session || selection.w < 2 || selection.h < 2)
      return;
    actionBusyRef.current = true;
    try {
      const effectiveAnnotations = commitActiveTextBox();
      if (effectiveAnnotations.length === 0 && !trResult && isTauri()) {
        // Ultra-fast native path: zero canvas.toBlob, zero IPC image bytes, instant standby pin handoff
        await createPinFromCapture({
          x: selection.x,
          y: selection.y,
          width: selection.w,
          height: selection.h,
        });
      } else {
        const origPng = await exportSelectionPng(src, selection, effectiveAnnotations);
        const transPng = trResult
          ? await exportTranslatedSelectionPng(src, selection, trResult.blocks, effectiveAnnotations)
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
  }, [selection, session, trResult, flashToast, commitActiveTextBox, getActiveCaptureSource]);

  const handleSave = useCallback(async () => {
    const src = getActiveCaptureSource();
    if (actionBusyRef.current || !src || !selection || selection.w < 2 || selection.h < 2) return;
    actionBusyRef.current = true;
    let saved = false;
    try {
      const effectiveAnnotations = commitActiveTextBox();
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

      const hasCustomLayers =
        effectiveAnnotations.length > 0 || (Boolean(trResult) && !comparingOriginal);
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
            ? await exportTranslatedSelectionPng(src, selection, trResult.blocks, effectiveAnnotations)
            : await exportSelectionPng(src, selection, effectiveAnnotations);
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
  }, [selection, session, trResult, comparingOriginal, flashToast, commitActiveTextBox, getActiveCaptureSource]);

  const handleUndo = useCallback(() => {
    if (activeTextBoxRef.current) {
      commitActiveTextBox();
    }
    setAnnotations((prev) => {
      if (prev.length === 0) return prev;
      const last = prev[prev.length - 1];
      setRedoStack((r) => [...r, last]);
      const next = prev.slice(0, -1);
      annotationsRef.current = next;
      return next;
    });
  }, [commitActiveTextBox]);

  const handleRedo = useCallback(() => {
    setRedoStack((prev) => {
      if (prev.length === 0) return prev;
      const last = prev[prev.length - 1];
      setAnnotations((a) => {
        const next = [...a, last];
        annotationsRef.current = next;
        return next;
      });
      return prev.slice(0, -1);
    });
  }, []);

  const triggerOcrForSelection = useCallback(
    async (selOverride?: SelectionRect) => {
      const targetSel = selOverride ?? selection;
      const src = getActiveCaptureSource();
      if (!src || !targetSel || targetSel.w < 8 || targetSel.h < 8) return;

      if (!selOverride && ocrResult) {
        setOcrResult(null);
        setSelectedOcrIds(new Set());
        return;
      }

      const effectiveAnnotations = commitActiveTextBox();
      setActiveTool("none");
      setOcrLoading(true);
      try {
        // Apply user mosaic redactions before OCR so redacted sensitive regions are never read
        const mosaicRedactions = effectiveAnnotations.filter((a) => a.type === "mosaic");
        const rawPng = await exportSelectionPng(src, targetSel, mosaicRedactions);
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
    [selection, ocrResult, flashToast, settings.language, commitActiveTextBox, getActiveCaptureSource]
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
      const src = getActiveCaptureSource();
      if (!src || !targetSel || targetSel.w < 8 || targetSel.h < 8) return;

      if (!opts?.forceRun && !opts?.selOverride && !opts?.langOverride && trResult) {
        setTrResult(null);
        setComparingOriginal(false);
        return;
      }

      const seq = ++trSeqRef.current;
      const nextLang = opts?.langOverride ?? targetLang;
      const effectiveAnnotations = commitActiveTextBox();
      setActiveTool("none");
      setOcrResult(null);
      setSelectedOcrIds(new Set());
      setTrLoading(true);
      setComparingOriginal(false);

      try {
        // Apply user mosaic redactions before OCR/cloud translation so redacted content never leaks
        const mosaicRedactions = effectiveAnnotations.filter((a) => a.type === "mosaic");
        const cached =
          opts?.selOverride || mosaicRedactions.length > 0
            ? null
            : trResult?.ocr ?? ocrResult ?? null;
        const rawPng = cached
          ? new Uint8Array(0)
          : await exportSelectionPng(src, targetSel, mosaicRedactions);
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
    [selection, trResult, ocrResult, targetLang, flashToast, settings.language, commitActiveTextBox, getActiveCaptureSource]
  );

  // Keyboard shortcuts
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const targetEl = e.target as HTMLElement | null;
      const targetTag = targetEl?.tagName;
      const isTextLikeInput =
        targetTag === "INPUT" && (targetEl as HTMLInputElement).type !== "range";
      const isEditingField =
        Boolean(activeTextBox) ||
        isTextLikeInput ||
        targetTag === "TEXTAREA" ||
        targetTag === "SELECT";
      if (isEditingField) {
        if (activeTextBox && e.key === "Escape") {
          e.preventDefault();
          commitActiveTextBox();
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
          selectTool("none");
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
        if (k === "r") selectTool((v) => (v === "rect" ? "none" : "rect"));
        else if (k === "a") selectTool((v) => (v === "arrow" ? "none" : "arrow"));
        else if (k === "m") selectTool((v) => (v === "mosaic" ? "none" : "mosaic"));
        else if (k === "t") selectTool((v) => (v === "text" ? "none" : "text"));
        else if (k === "o") void triggerOcrForSelection();
        else if (k === "e") void triggerTranslateForSelection();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    activeTextBox,
    activeTool,
    commitActiveTextBox,
    selectTool,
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

  const startTextBoxMove = (e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    if (!activeTextBox || !selection) return;
    const pt = toCanvasCoords(e.clientX, e.clientY);
    setTextBoxDrag({
      kind: "move",
      startX: pt.x,
      startY: pt.y,
      initial: {
        x: activeTextBox.x,
        y: activeTextBox.y,
        width: activeTextBox.width,
        height: activeTextBox.height,
      },
    });
  };

  const startTextBoxResize = (handle: TextResizeHandle, e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    if (!activeTextBox || !selection) return;
    const pt = toCanvasCoords(e.clientX, e.clientY);
    setTextBoxDrag({
      kind: "resize",
      handle,
      startX: pt.x,
      startY: pt.y,
      initial: {
        x: activeTextBox.x,
        y: activeTextBox.y,
        width: activeTextBox.width,
        height: activeTextBox.height,
      },
    });
  };

  useEffect(() => {
    if (!textBoxDrag || !selection) return;
    const scale = getDisplayScale();
    const onWinMove = (e: MouseEvent) => {
      const pt = toCanvasCoords(e.clientX, e.clientY);
      const dx = pt.x - textBoxDrag.startX;
      const dy = pt.y - textBoxDrag.startY;
      setActiveTextBox((prev) => {
        if (!prev) return null;
        const { initial } = textBoxDrag;
        if (textBoxDrag.kind === "move") {
          const nx = Math.max(0, Math.min(selection.w - initial.width, initial.x + dx));
          const ny = Math.max(0, Math.min(selection.h - initial.height, initial.y + dy));
          return { ...prev, x: nx, y: ny };
        }
        const minW = Math.max(Math.round(56 * scale), Math.round(prev.fontSize * 2));
        const minH = Math.max(
          Math.round(30 * scale),
          Math.round(prev.fontSize * TEXT_LINE_HEIGHT + TEXT_BOX_PAD_Y * 2)
        );
        let left = initial.x;
        let top = initial.y;
        let right = initial.x + initial.width;
        let bottom = initial.y + initial.height;
        const { handle } = textBoxDrag;
        if (handle.includes("w")) left = Math.min(right - minW, Math.max(0, initial.x + dx));
        if (handle.includes("e")) right = Math.max(left + minW, Math.min(selection.w, initial.x + initial.width + dx));
        if (handle.includes("n")) top = Math.min(bottom - minH, Math.max(0, initial.y + dy));
        if (handle.includes("s")) bottom = Math.max(top + minH, Math.min(selection.h, initial.y + initial.height + dy));
        return {
          ...prev,
          x: left,
          y: top,
          width: right - left,
          height: bottom - top,
        };
      });
    };
    const onWinUp = () => {
      setTextBoxDrag(null);
      requestAnimationFrame(() => textInputRef.current?.focus());
    };
    window.addEventListener("mousemove", onWinMove);
    window.addEventListener("mouseup", onWinUp);
    return () => {
      window.removeEventListener("mousemove", onWinMove);
      window.removeEventListener("mouseup", onWinUp);
    };
  }, [textBoxDrag, selection, toCanvasCoords, getDisplayScale]);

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

      if (!inside && activeTextBoxRef.current) {
        // Clicking outside the selection while editing a text box finishes editing instead of wiping the selection
        commitActiveTextBox();
        return;
      }

      if (inside && activeTool !== "none") {
        const localX = pt.x - selection.x;
        const localY = pt.y - selection.y;
        const scale = getDisplayScale();
        if (activeTool === "text") {
          // CRITICAL: preventDefault stops the browser's default mousedown focus shift on the
          // non-focusable stage div from immediately blurring the newly mounted <textarea>!
          e.preventDefault();
          commitActiveTextBox();
          const fontSize = Math.round(
            (TEXT_FONT_SIZES[textSizeIdx] ?? TEXT_FONT_SIZES[1]) * scale
          );
          const defaultW = Math.min(selection.w, Math.max(Math.round(180 * scale), fontSize * 6));
          const defaultH = Math.min(
            selection.h,
            Math.max(Math.round(38 * scale), Math.round(fontSize * TEXT_LINE_HEIGHT + TEXT_BOX_PAD_Y * 2 + 4))
          );
          const bx = Math.max(0, Math.min(selection.w - defaultW, localX));
          const by = Math.max(0, Math.min(selection.h - defaultH, localY));
          setActiveTextBox({
            id: null,
            focusKey: ++textBoxSeqRef.current,
            x: bx,
            y: by,
            width: defaultW,
            height: defaultH,
            value: "",
            color: activeColor,
            fontSize,
          });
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
          const lvl = MOSAIC_LEVELS[mosaicLevel - 1] ?? MOSAIC_LEVELS[1];
          const blockSize = Math.round(lvl.block * scale);
          const brushSize = Math.round(mosaicBrushSize * scale);
          setDraftAnno({
            id,
            type: "mosaic",
            mode: mosaicMode,
            style: mosaicStyle,
            x: localX,
            y: localY,
            w: 0,
            h: 0,
            blockSize,
            brushSize,
            color: mosaicSolidColor,
            points: mosaicMode === "brush" ? [{ x: localX, y: localY }] : undefined,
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
    const activeSrc = getActiveCaptureSource();
    const activeDims = getSourceDims(activeSrc);
    const srcW = activeDims.w || session?.width || 0;
    const srcH = activeDims.h || session?.height || 0;

    if (
      imageReady &&
      settings.showMagnifier &&
      (!selection || dragState?.kind === "create" || dragState?.kind === "resize")
    ) {
      updateMagnifierDirect(e.clientX, e.clientY, pt.x, pt.y);
    }

    // Update live freehand mosaic brush ring via DOM ref (zero React re-renders)
    if (brushCursorRef.current) {
      const showBrush =
        activeTool === "mosaic" &&
        mosaicMode === "brush" &&
        Boolean(selection) &&
        !dragState &&
        !textBoxDrag &&
        !(e.target as HTMLElement).closest("[data-capture-ui]") &&
        selection !== null &&
        pt.x >= selection.x &&
        pt.x <= selection.x + selection.w &&
        pt.y >= selection.y &&
        pt.y <= selection.y + selection.h;
      if (showBrush) {
        const dia = mosaicBrushSize;
        brushCursorRef.current.style.width = `${dia}px`;
        brushCursorRef.current.style.height = `${dia}px`;
        brushCursorRef.current.style.transform = `translate3d(${e.clientX - dia / 2}px, ${e.clientY - dia / 2}px, 0)`;
        brushCursorRef.current.style.opacity = "1";
      } else {
        brushCursorRef.current.style.opacity = "0";
      }
    }

    if (draftAnno && selection) {
      const localX = Math.max(0, Math.min(selection.w, pt.x - selection.x));
      const localY = Math.max(0, Math.min(selection.h, pt.y - selection.y));
      if (draftAnno.type === "rect") {
        setDraftAnno({ ...draftAnno, w: localX - draftAnno.x, h: localY - draftAnno.y });
      } else if (draftAnno.type === "mosaic") {
        if (draftAnno.mode === "brush") {
          const prevPts = draftAnno.points ?? [];
          const last = prevPts[prevPts.length - 1];
          if (!last || Math.hypot(localX - last.x, localY - last.y) >= 1.5) {
            setDraftAnno({ ...draftAnno, points: [...prevPts, { x: localX, y: localY }] });
          }
        } else {
          setDraftAnno({ ...draftAnno, w: localX - draftAnno.x, h: localY - draftAnno.y });
        }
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
        (draftAnno.type === "rect" && Math.abs(draftAnno.w) > 4 && Math.abs(draftAnno.h) > 4) ||
        (draftAnno.type === "mosaic" &&
          (draftAnno.mode === "brush"
            ? (draftAnno.points?.length ?? 0) >= 1
            : Math.abs(draftAnno.w) > 4 && Math.abs(draftAnno.h) > 4));
      if (valid) {
        setAnnotations((prev) => {
          const next = [...prev, draftAnno];
          annotationsRef.current = next;
          return next;
        });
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
      onWheel={(e) => {
        if (
          activeTool === "mosaic" &&
          mosaicMode === "brush" &&
          selection &&
          !(e.target as HTMLElement).closest("[data-capture-ui]")
        ) {
          const delta = e.deltaY < 0 ? 2 : -2;
          setMosaicBrushSize((prev) => {
            const next = Math.max(MOSAIC_BRUSH_MIN, Math.min(MOSAIC_BRUSH_MAX, prev + delta));
            if (brushCursorRef.current && cursorRef.current) {
              brushCursorRef.current.style.width = `${next}px`;
              brushCursorRef.current.style.height = `${next}px`;
              brushCursorRef.current.style.transform = `translate3d(${cursorRef.current.x - next / 2}px, ${cursorRef.current.y - next / 2}px, 0)`;
            }
            return next;
          });
        }
      }}
      onMouseLeave={() => {
        if (brushCursorRef.current) brushCursorRef.current.style.opacity = "0";
      }}
      onContextMenu={(e) => e.preventDefault()}
    >
      <canvas
        ref={bgCanvasRef}
        className={renderMode === "canvas" ? "block h-full w-full" : "hidden"}
      />
      <img
        ref={bgImgRef}
        alt=""
        crossOrigin="anonymous"
        draggable={false}
        className={renderMode === "img" ? "block h-full w-full" : "hidden"}
      />

      {/* Lightweight GPU-composited scrims (rendered on Frame 0 before atomic uncloak) */}
      {imageReady && !activeRect && !detectRect && (
        <div className="pointer-events-none fixed inset-0 z-10 bg-black/38" />
      )}
      {imageReady && !activeRect && detectRect && (
        <HoleScrim rect={detectRect} bgClass="bg-black/38" />
      )}
      {imageReady && activeRect && <HoleScrim rect={activeRect} bgClass="bg-black/50" />}

      {/* Smart Window Detection Highlight */}
      {imageReady && detectRect && (
        <div
          style={{
            left: detectRect.x,
            top: detectRect.y,
            width: detectRect.w,
            height: detectRect.h,
          }}
          className="pointer-events-none fixed z-20 border-2 border-[#38BDF8] shadow-[inset_0_0_0_1px_rgba(56,189,248,0.45)]"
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
              sourceCanvas={getActiveCaptureSource()}
              selection={selection}
              sweepKey={sweepKey}
            />
          )}

          <AnnotationCanvas
            selection={selection}
            annotations={annotations}
            draft={draftAnno}
            sourceCanvas={getActiveCaptureSource()}
            editingTextId={activeTextBox?.id ?? null}
          />

          {/* Interactive hit targets for committed text boxes when Text tool is active */}
          {activeTool === "text" &&
            annotations
              .filter(
                (a): a is TextAnnotation => a.type === "text" && a.id !== activeTextBox?.id
              )
              .map((item) => {
                const scaleX = activeRect.w / Math.max(1, selection.w);
                const scaleY = activeRect.h / Math.max(1, selection.h);
                return (
                  <div
                    key={item.id}
                    data-capture-ui
                    onMouseDown={(e) => {
                      e.preventDefault();
                      e.stopPropagation();
                      commitActiveTextBox();
                      setActiveColor(item.color);
                      const logicalFs = item.fontSize / getDisplayScale();
                      let bestIdx = 1;
                      let bestDiff = Number.POSITIVE_INFINITY;
                      TEXT_FONT_SIZES.forEach((sz, idx) => {
                        const d = Math.abs(sz - logicalFs);
                        if (d < bestDiff) {
                          bestDiff = d;
                          bestIdx = idx;
                        }
                      });
                      setTextSizeIdx(bestIdx);
                      setActiveTextBox({
                        id: item.id,
                        focusKey: ++textBoxSeqRef.current,
                        x: item.x,
                        y: item.y,
                        width: item.width,
                        height: item.height,
                        value: item.text,
                        color: item.color,
                        fontSize: item.fontSize,
                      });
                    }}
                    style={{
                      left: item.x * scaleX,
                      top: item.y * scaleY,
                      width: Math.max(24, item.width * scaleX),
                      height: Math.max(20, item.height * scaleY),
                    }}
                    className="group/tb absolute z-35 cursor-text rounded-[3px] border border-transparent transition-colors hover:border-dashed hover:border-[#38BDF8]/80"
                  >
                    <button
                      type="button"
                      title={t("deleteTextBox")}
                      onMouseDown={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                      }}
                      onClick={(e) => {
                        e.stopPropagation();
                        setAnnotations((prev) => {
                          const next = prev.filter((a) => a.id !== item.id);
                          annotationsRef.current = next;
                          return next;
                        });
                        setRedoStack([]);
                      }}
                      className="absolute -right-2.5 -top-2.5 flex h-5 w-5 cursor-pointer items-center justify-center rounded-full border border-white/30 bg-[#18181D]/90 text-white opacity-0 shadow-md transition hover:scale-105 hover:border-[#D92B3A] hover:bg-[#D92B3A] group-hover/tb:opacity-100"
                    >
                      <Icon name="x" size={11} />
                    </button>
                  </div>
                );
              })}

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

          {activeTextBox && (() => {
            const scaleX = activeRect.w / Math.max(1, selection.w);
            const scaleY = activeRect.h / Math.max(1, selection.h);
            const cssX = activeTextBox.x * scaleX;
            const cssY = activeTextBox.y * scaleY;
            const cssW = Math.max(40, activeTextBox.width * scaleX);
            const cssH = Math.max(24, activeTextBox.height * scaleY);
            const cssFontSize = Math.max(11, activeTextBox.fontSize * scaleY);
            const cssPadX = TEXT_BOX_PAD_X * scaleX;
            const cssPadY = TEXT_BOX_PAD_Y * scaleY;
            return (
              <div
                data-capture-ui
                style={{
                  left: cssX,
                  top: cssY,
                  width: cssW,
                  height: cssH,
                }}
                className="absolute z-40 rounded-[3px] border-[1.5px] border-dashed border-[#38BDF8] bg-transparent"
              >
                {/* Invisible border drag strips for repositioning the text box */}
                <div
                  onMouseDown={startTextBoxMove}
                  className="absolute -top-1.5 left-1.5 right-1.5 z-10 h-3 cursor-move"
                />
                <div
                  onMouseDown={startTextBoxMove}
                  className="absolute -bottom-1.5 left-1.5 right-1.5 z-10 h-3 cursor-move"
                />
                <div
                  onMouseDown={startTextBoxMove}
                  className="absolute bottom-1.5 -left-1.5 top-1.5 z-10 w-3 cursor-move"
                />
                <div
                  onMouseDown={startTextBoxMove}
                  className="absolute bottom-1.5 -right-1.5 top-1.5 z-10 w-3 cursor-move"
                />

                {/* 7 Resize Handles (corners & edges; top-right reserved for Delete × button) */}
                {TEXT_RESIZE_HANDLES.map((h) => (
                  <div
                    key={h.id}
                    onMouseDown={(e) => startTextBoxResize(h.id, e)}
                    style={{ cursor: h.cursor }}
                    className={`absolute z-20 h-2 w-2 rounded-[2px] border border-[#0067C0] bg-white shadow-sm ${h.cls}`}
                  />
                ))}

                {/* Top-Right Delete Button (×) */}
                <button
                  type="button"
                  title={t("deleteTextBox")}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                  }}
                  onClick={(e) => {
                    e.stopPropagation();
                    deleteActiveTextBox();
                  }}
                  className="absolute -right-2.5 -top-2.5 z-30 flex h-5 w-5 cursor-pointer items-center justify-center rounded-full border border-white/30 bg-[#18181D]/90 text-white shadow-md transition hover:scale-105 hover:border-[#D92B3A] hover:bg-[#D92B3A]"
                >
                  <Icon name="x" size={11} />
                </button>

                <textarea
                  ref={textInputRef}
                  autoFocus
                  spellCheck={false}
                  value={activeTextBox.value}
                  onMouseDown={(e) => e.stopPropagation()}
                  onChange={(e) =>
                    setActiveTextBox((prev) => (prev ? { ...prev, value: e.target.value } : null))
                  }
                  onKeyDown={(e) => {
                    e.stopPropagation();
                    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
                      e.preventDefault();
                      commitActiveTextBox();
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      commitActiveTextBox();
                    }
                  }}
                  style={{
                    color: activeTextBox.color,
                    fontSize: cssFontSize,
                    lineHeight: TEXT_LINE_HEIGHT,
                    fontFamily: TEXT_FONT_FAMILY,
                    paddingLeft: cssPadX,
                    paddingRight: cssPadX,
                    paddingTop: cssPadY,
                    paddingBottom: cssPadY,
                    textShadow: "0 0 2px rgba(0,0,0,0.45), 0 0 1px rgba(0,0,0,0.65)",
                    overflowWrap: "anywhere",
                    wordBreak: "break-word",
                  }}
                  className="block h-full w-full resize-none overflow-hidden border-0 bg-transparent font-semibold outline-none select-text"
                />
              </div>
            );
          })()}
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
              className={`absolute right-0 flex items-center gap-1.5 rounded-[9px] border px-2.5 py-1.5 whitespace-nowrap backdrop-blur-2xl ${
                subBarAbove ? "bottom-[calc(100%+6px)]" : "top-[calc(100%+6px)]"
              }`}
              style={{
                background: "var(--bg-acrylic-strong)",
                borderColor: "var(--border-2)",
                boxShadow: "var(--shadow-flyout)",
              }}
            >
              {activeTool === "mosaic" ? (
                <>
                  {/* Mode Toggle: Rect vs Freehand Brush */}
                  <div
                    className="flex items-center rounded-[6px] p-0.5"
                    style={{ background: "var(--bg-subtle)" }}
                  >
                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => setMosaicMode("rect")}
                      className={`flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11px] font-medium transition ${
                        mosaicMode === "rect"
                          ? "border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                          : "text-[var(--fg-secondary)] hover:text-[var(--fg-primary)]"
                      }`}
                    >
                      <Icon name="square" size={12} />
                      <span>{t("mosaicRect")}</span>
                    </button>
                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => setMosaicMode("brush")}
                      className={`flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11px] font-medium transition ${
                        mosaicMode === "brush"
                          ? "border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                          : "text-[var(--fg-secondary)] hover:text-[var(--fg-primary)]"
                      }`}
                    >
                      <Icon name="pen" size={12} />
                      <span>{t("mosaicBrush")}</span>
                    </button>
                  </div>

                  <div className="mx-0.5 h-4 w-px bg-[var(--border-2)]" />

                  {/* Style Toggle: Pixel Mosaic vs Opaque Solid Color Block */}
                  <div
                    className="flex items-center rounded-[6px] p-0.5"
                    style={{ background: "var(--bg-subtle)" }}
                  >
                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => setMosaicStyle("pixel")}
                      className={`flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11px] font-medium transition ${
                        mosaicStyle === "pixel"
                          ? "border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                          : "text-[var(--fg-secondary)] hover:text-[var(--fg-primary)]"
                      }`}
                    >
                      <Icon name="grid" size={12} />
                      <span>{t("mosaicPixel")}</span>
                    </button>
                    <button
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => setMosaicStyle("solid")}
                      className={`flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11px] font-medium transition ${
                        mosaicStyle === "solid"
                          ? "border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                          : "text-[var(--fg-secondary)] hover:text-[var(--fg-primary)]"
                      }`}
                    >
                      <span
                        className="inline-block h-2.5 w-2.5 rounded-[2px] border border-current"
                        style={{ background: "currentColor" }}
                      />
                      <span>{t("mosaicSolid")}</span>
                    </button>
                  </div>

                  {/* Pixel Mosaic Level Selector */}
                  {mosaicStyle === "pixel" && (
                    <>
                      <div className="mx-0.5 h-4 w-px bg-[var(--border-2)]" />
                      <span className="text-[11px] text-[var(--fg-secondary)]">
                        {t("mosaicLevel")}
                      </span>
                      <div className="flex items-center gap-0.5">
                        {MOSAIC_LEVELS.map((lv) => (
                          <button
                            key={lv.level}
                            type="button"
                            onMouseDown={(e) => e.preventDefault()}
                            onClick={() => setMosaicLevel(lv.level)}
                            title={`${lv.block}px`}
                            className={`flex h-6 min-w-6 cursor-pointer items-center justify-center rounded-[6px] px-1.5 text-[11px] font-semibold transition ${
                              mosaicLevel === lv.level
                                ? "border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                                : "text-[var(--fg-secondary)] hover:bg-[var(--bg-subtle-hover)]"
                            }`}
                          >
                            {t(lv.key)}
                          </button>
                        ))}
                      </div>
                    </>
                  )}

                  {/* Stepless Continuous Brush Size Slider */}
                  {mosaicMode === "brush" && (
                    <>
                      <div className="mx-0.5 h-4 w-px bg-[var(--border-2)]" />
                      <label className="flex items-center gap-1.5 text-[11px] text-[var(--fg-secondary)]">
                        <span>{t("mosaicBrushSize")}</span>
                        <input
                          type="range"
                          min={MOSAIC_BRUSH_MIN}
                          max={MOSAIC_BRUSH_MAX}
                          step={1}
                          value={mosaicBrushSize}
                          onMouseDown={(e) => e.stopPropagation()}
                          onMouseUp={(e) => e.currentTarget.blur()}
                          onChange={(e) => setMosaicBrushSize(Number(e.target.value))}
                          className="h-1.5 w-24 cursor-pointer accent-[var(--accent)]"
                        />
                        <span className="mono w-[32px] text-right text-[10.5px] text-[var(--fg-primary)]">
                          {mosaicBrushSize}px
                        </span>
                      </label>
                    </>
                  )}

                  {/* Solid Block Color Swatches */}
                  {mosaicStyle === "solid" && (
                    <>
                      <div className="mx-0.5 h-4 w-px bg-[var(--border-2)]" />
                      <div className="flex items-center gap-1.5">
                        {MOSAIC_SOLID_COLORS.map((c) => (
                          <button
                            key={c}
                            type="button"
                            onMouseDown={(e) => e.preventDefault()}
                            onClick={() => setMosaicSolidColor(c)}
                            style={{
                              background: c,
                              boxShadow:
                                mosaicSolidColor === c
                                  ? "0 0 0 2px var(--bg-acrylic-strong), 0 0 0 3.5px var(--accent)"
                                  : undefined,
                            }}
                            className="h-4 w-4 cursor-pointer rounded-full border border-white/30 transition-transform hover:scale-110"
                          />
                        ))}
                      </div>
                    </>
                  )}
                </>
              ) : activeTool === "text" ? (
                <>
                  {TEXT_FONT_SIZES.map((sz, idx) => (
                    <button
                      key={sz}
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setTextSizeIdx(idx);
                        const nextFs = Math.round(sz * getDisplayScale());
                        setActiveTextBox((prev) =>
                          prev
                            ? {
                                ...prev,
                                fontSize: nextFs,
                                height: Math.max(
                                  prev.height,
                                  Math.round(nextFs * TEXT_LINE_HEIGHT + TEXT_BOX_PAD_Y * 2 + 4)
                                ),
                              }
                            : null
                        );
                      }}
                      title={`${sz}px`}
                      className={`flex h-6 min-w-6 cursor-pointer items-center justify-center rounded-[6px] px-1.5 text-[11px] font-semibold ${
                        textSizeIdx === idx
                          ? "border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                          : "text-[var(--fg-secondary)] hover:bg-[var(--bg-subtle-hover)]"
                      }`}
                    >
                      {["S", "M", "L", "XL"][idx]}
                    </button>
                  ))}
                  <div className="mx-0.5 h-4 w-px bg-[var(--border-2)]" />
                  {PALETTE.map((c) => (
                    <button
                      key={c}
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setActiveColor(c);
                        setActiveTextBox((prev) => (prev ? { ...prev, color: c } : null));
                      }}
                      style={{
                        background: c,
                        boxShadow:
                          activeColor === c
                            ? "0 0 0 2px var(--bg-acrylic-strong), 0 0 0 3.5px var(--accent)"
                            : undefined,
                      }}
                      className="h-4 w-4 cursor-pointer rounded-full border border-white/30 transition-transform hover:scale-110"
                    />
                  ))}
                </>
              ) : (
                <>
                  {STROKES.map((s) => (
                    <button
                      key={s}
                      type="button"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => setStrokeWidth(s)}
                      title={`${s}px`}
                      className={`flex h-6 min-w-6 cursor-pointer items-center justify-center rounded-[6px] px-1 text-[11px] font-semibold ${
                        strokeWidth === s
                          ? "border border-[var(--accent-border)] bg-[var(--accent-soft)] text-[var(--accent)]"
                          : "text-[var(--fg-secondary)] hover:bg-[var(--bg-subtle-hover)]"
                      }`}
                    >
                      <span
                        style={{
                          width: s + 3,
                          height: s + 3,
                          background: strokeWidth === s ? "var(--accent)" : "var(--fg-primary)",
                        }}
                        className="block rounded-full"
                      />
                    </button>
                  ))}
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
                      className="h-4 w-4 cursor-pointer rounded-full border border-white/30 transition-transform hover:scale-110"
                    />
                  ))}
                </>
              )}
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
              onClick={() => selectTool((v) => (v === "rect" ? "none" : "rect"))}
            >
              <Icon name="square" />
            </ToolBtn>
            <ToolBtn
              active={activeTool === "arrow"}
              title={t("tipArrow")}
              onClick={() => selectTool((v) => (v === "arrow" ? "none" : "arrow"))}
            >
              <Icon name="arrowUpRight" />
            </ToolBtn>
            <ToolBtn
              active={activeTool === "mosaic"}
              title={t("tipMosaic")}
              onClick={() => selectTool((v) => (v === "mosaic" ? "none" : "mosaic"))}
            >
              <Icon name="grid" />
            </ToolBtn>
            <ToolBtn
              active={activeTool === "text"}
              title={t("tipText")}
              onClick={() => selectTool((v) => (v === "text" ? "none" : "text"))}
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

      {/* Live Freehand Mosaic Brush Ring (positioned via GPU transform without React re-renders) */}
      <div
        ref={brushCursorRef}
        style={{
          left: 0,
          top: 0,
          opacity: 0,
          borderColor: mosaicStyle === "solid" ? mosaicSolidColor : "rgba(255,255,255,0.9)",
          background: mosaicStyle === "solid" ? `${mosaicSolidColor}28` : "transparent",
        }}
        className="pointer-events-none fixed z-45 rounded-full border-2 shadow-[0_0_0_1px_rgba(0,0,0,0.65)] will-change-transform"
      />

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
