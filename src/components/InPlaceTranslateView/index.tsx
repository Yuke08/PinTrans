import React, { useEffect, useRef } from "react";
import type {
  InPlaceTranslateResult,
  SelectionRect,
  TranslatedParagraph,
  VectorAnnotation,
} from "@/types";
import { exportSelectionPng, type CaptureImageSource } from "@/components/AnnotationCanvas";

const UI_FONT = `"Segoe UI Variable Text", "Segoe UI", "Microsoft YaHei UI", system-ui, sans-serif`;

/**
 * Wraps mixed CJK / Latin text cleanly to fit within maxWidth using Canvas measureText,
 * breaking overly long single tokens (e.g. URLs/identifiers) so lines never overflow horizontally.
 */
function wrapText(ctx: CanvasRenderingContext2D, text: string, maxWidth: number): string[] {
  const lines: string[] = [];
  const rawParagraphs = text.split(/\r?\n/);

  for (const para of rawParagraphs) {
    if (!para.trim()) continue;
    let current = "";
    // Tokenize keeping words together for Latin while splitting CJK per character
    const tokens =
      para.match(/[\u4E00-\u9FFF\u3040-\u30FF\uAC00-\uD7AF\uFF00-\uFFEF]|[a-zA-Z0-9_.-]+|\s+|./g) ??
      [];

    for (const token of tokens) {
      const candidate = current ? current + token : token.trimStart();
      if (ctx.measureText(candidate).width <= maxWidth) {
        current = candidate;
      } else {
        if (current.trim()) lines.push(current.trimEnd());
        const nextTok = token.trimStart();
        if (nextTok && ctx.measureText(nextTok).width > maxWidth) {
          // Break single oversized token character-by-character so it never clips horizontally
          let chunk = "";
          for (const ch of nextTok) {
            if (chunk && ctx.measureText(chunk + ch).width > maxWidth) {
              lines.push(chunk);
              chunk = ch;
            } else {
              chunk += ch;
            }
          }
          current = chunk;
        } else {
          current = nextTok;
        }
      }
    }
    if (current.trim()) lines.push(current.trimEnd());
  }

  return lines.length > 0 ? lines : [text];
}

/**
 * Binary-searches the optimal font size so wrapped translated text fits cleanly inside
 * the source paragraph bounding box without overlapping lines, clipping, or collapsing too small.
 */
function fitParagraphTypography(
  ctx: CanvasRenderingContext2D,
  text: string,
  boxW: number,
  boxH: number,
  avgLineHeight: number
): { fontSize: number; lineHeight: number; lines: string[] } {
  const padX = Math.max(3, Math.min(6, boxW * 0.025));
  const padY = Math.max(1, Math.min(3, boxH * 0.05));
  const innerW = Math.max(20, boxW - padX * 2);
  const innerH = Math.max(10, boxH - padY * 2);

  let lo = 8;
  let hi = Math.max(11, Math.min(48, Math.round(avgLineHeight * 0.86)));
  if (hi < lo) hi = lo;

  ctx.font = `600 ${lo}px ${UI_FONT}`;
  let best = {
    fontSize: lo,
    lineHeight: lo * 1.16,
    lines: wrapText(ctx, text, innerW),
  };

  while (lo <= hi) {
    const mid = Math.floor((lo + hi) / 2);
    ctx.font = `600 ${mid}px ${UI_FONT}`;
    const lines = wrapText(ctx, text, innerW);
    const lh = lines.length === 1 ? mid * 1.12 : mid * 1.18;
    const totalH = (lines.length - 1) * lh + mid;

    if (totalH <= innerH) {
      best = { fontSize: mid, lineHeight: lh, lines };
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }

  // Re-wrap once at best font size and guarantee line count never exceeds available height
  ctx.font = `600 ${best.fontSize}px ${UI_FONT}`;
  const wrapped = wrapText(ctx, text, innerW);
  const maxLines = Math.max(1, Math.floor((innerH + (best.lineHeight - best.fontSize)) / best.lineHeight));
  if (wrapped.length > maxLines) {
    const kept = wrapped.slice(0, maxLines);
    let last = kept[kept.length - 1] ?? "";
    while (last.length > 1 && ctx.measureText(`${last}…`).width > innerW) {
      last = last.slice(0, -1);
    }
    kept[kept.length - 1] = `${last}…`;
    best.lines = kept;
  } else {
    best.lines = wrapped;
  }

  return best;
}

interface LayoutPatch {
  block: TranslatedParagraph;
  rx: number;
  ry: number;
  rw: number;
  rh: number;
}

/**
 * Computes clamped, non-overlapping patch rectangles for all translatable blocks so
 * adjacent translated paragraphs never paint over each other or overflow canvas bounds.
 */
function buildNonOverlappingPatches(
  blocks: TranslatedParagraph[],
  canvasW: number,
  canvasH: number
): LayoutPatch[] {
  const patches: LayoutPatch[] = [];
  for (const b of blocks) {
    const tr = b.translated.trim();
    if (!tr || tr === b.original.trim()) continue;
    const padX = 3;
    const padY = 2;
    const rx = Math.max(0, Math.floor(b.x - padX));
    const ry = Math.max(0, Math.floor(b.y - padY));
    const rw = Math.max(8, Math.min(canvasW - rx, Math.ceil(b.width + padX * 2)));
    const rh = Math.max(10, Math.min(canvasH - ry, Math.ceil(b.height + padY * 2)));
    patches.push({ block: b, rx, ry, rw, rh });
  }

  patches.sort((a, b) => a.ry - b.ry || a.rx - b.rx);

  for (let i = 0; i < patches.length; i++) {
    for (let j = i + 1; j < patches.length; j++) {
      const a = patches[i];
      const b = patches[j];
      const overlapX = Math.min(a.rx + a.rw, b.rx + b.rw) - Math.max(a.rx, b.rx);
      if (overlapX <= 2) continue;

      const aBottom = a.ry + a.rh;
      if (aBottom > b.ry) {
        const mid = Math.floor((aBottom + b.ry) / 2);
        const nextAh = Math.max(10, mid - a.ry);
        const nextBy = Math.min(canvasH - 10, Math.max(a.ry + nextAh + 1, mid + 1));
        const origBBottom = b.ry + b.rh;
        a.rh = nextAh;
        b.ry = nextBy;
        b.rh = Math.max(10, Math.min(canvasH - nextBy, origBBottom - nextBy));
      }
    }
  }

  return patches;
}

/**
 * Draws all translated paragraph patches onto a target 2D canvas context.
 * Uses seamless median-color fill on solid backgrounds and frosted blur + tinted backing on complex backgrounds.
 */
export function drawTranslatedBlocksOnCanvas(
  ctx: CanvasRenderingContext2D,
  blocks: TranslatedParagraph[],
  baseSource?: CanvasImageSource | null,
  sourceOffsetX = 0,
  sourceOffsetY = 0
): void {
  const canvasW = ctx.canvas.width;
  const canvasH = ctx.canvas.height;
  const patches = buildNonOverlappingPatches(blocks, canvasW, canvasH);

  for (const { block: b, rx, ry, rw, rh } of patches) {
    const [r, g, bl] = b.bgColor;
    const [fr, fg, fb] = b.fgColor;

    ctx.save();
    ctx.beginPath();
    ctx.roundRect(rx, ry, rw, rh, 4);
    ctx.clip();

    if (b.isComplexBg && baseSource) {
      // Soft local Gaussian blur + translucent tinted backing for gradients/photos
      ctx.filter = "blur(6px)";
      ctx.drawImage(
        baseSource,
        sourceOffsetX + rx,
        sourceOffsetY + ry,
        rw,
        rh,
        rx,
        ry,
        rw,
        rh
      );
      ctx.filter = "none";
      ctx.fillStyle = `rgba(${r}, ${g}, ${bl}, 0.84)`;
      ctx.fillRect(rx, ry, rw, rh);
    } else {
      ctx.fillStyle = `rgb(${r}, ${g}, ${bl})`;
      ctx.fillRect(rx, ry, rw, rh);
    }

    const fit = fitParagraphTypography(ctx, b.translated, rw, rh, b.avgLineHeight);
    ctx.font = `600 ${fit.fontSize}px ${UI_FONT}`;
    ctx.fillStyle = `rgb(${fr}, ${fg}, ${fb})`;
    ctx.textBaseline = "top";

    const padX = Math.max(3, Math.min(6, rw * 0.025));
    const totalTextH =
      fit.lines.length > 0 ? (fit.lines.length - 1) * fit.lineHeight + fit.fontSize : 0;
    let startY = ry + Math.max(1, (rh - totalTextH) / 2);

    for (const line of fit.lines) {
      ctx.fillText(line, rx + padX, startY);
      startY += fit.lineHeight;
    }

    ctx.restore();
  }
}

interface InPlaceTranslateViewProps {
  result: InPlaceTranslateResult;
  visible: boolean;
  sourceCanvas: CaptureImageSource | null;
  selection: SelectionRect;
  sweepKey: number;
}

/**
 * Live WeChat-style in-place overlay rendered directly over the captured region.
 */
export const InPlaceTranslateView: React.FC<InPlaceTranslateViewProps> = ({
  result,
  visible,
  sourceCanvas,
  selection,
  sweepKey,
}) => {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    canvas.width = Math.max(1, result.imageWidth);
    canvas.height = Math.max(1, result.imageHeight);
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    ctx.clearRect(0, 0, canvas.width, canvas.height);
    drawTranslatedBlocksOnCanvas(ctx, result.blocks, sourceCanvas, selection.x, selection.y);
  }, [result, sourceCanvas, selection]);

  return (
    <div
      className={`pointer-events-none absolute inset-0 z-15 overflow-hidden transition-all duration-300 ${
        visible ? "opacity-100 [clip-path:inset(0_0_0_0)]" : "opacity-0 [clip-path:inset(0_100%_0_0)]"
      }`}
    >
      <canvas ref={canvasRef} className="block h-full w-full" />
      {visible && <div key={sweepKey} className="scan-reveal-beam" />}
    </div>
  );
};

/**
 * Composites: Base Screenshot -> In-Place Translated Overlay -> Independent Vector Annotations
 * into final PNG bytes for Clipboard Copy, PNG Save, or Dual-Layer Pinning.
 */
export async function exportTranslatedSelectionPng(
  sourceCanvas: CaptureImageSource,
  selection: SelectionRect,
  blocks: TranslatedParagraph[],
  annotations: VectorAnnotation[]
): Promise<Uint8Array> {
  const baseCanvas = document.createElement("canvas");
  baseCanvas.width = Math.max(1, Math.round(selection.w));
  baseCanvas.height = Math.max(1, Math.round(selection.h));
  const ctx = baseCanvas.getContext("2d")!;

  ctx.drawImage(
    sourceCanvas,
    selection.x,
    selection.y,
    selection.w,
    selection.h,
    0,
    0,
    baseCanvas.width,
    baseCanvas.height
  );

  drawTranslatedBlocksOnCanvas(ctx, blocks, sourceCanvas, selection.x, selection.y);

  // Layer independent vector annotations cleanly on top of translated pixels
  return exportSelectionPng(
    baseCanvas,
    { x: 0, y: 0, w: baseCanvas.width, h: baseCanvas.height },
    annotations
  );
}

/**
 * Renders an in-place translated PNG directly from an existing Pin's original PNG bytes.
 */
export async function renderTranslatedFromPngBytes(
  originalPng: Uint8Array,
  blocks: TranslatedParagraph[]
): Promise<Uint8Array> {
  const blob = new Blob([originalPng.buffer as ArrayBuffer], { type: "image/png" });
  const bitmap = await createImageBitmap(blob);
  const canvas = document.createElement("canvas");
  canvas.width = bitmap.width;
  canvas.height = bitmap.height;
  const ctx = canvas.getContext("2d")!;
  ctx.drawImage(bitmap, 0, 0);
  drawTranslatedBlocksOnCanvas(ctx, blocks, bitmap, 0, 0);
  bitmap.close();

  const outBlob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
  if (!outBlob) throw new Error("Failed to encode translated pin PNG");
  return new Uint8Array(await outBlob.arrayBuffer());
}
