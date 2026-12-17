import React, { useEffect, useMemo, useRef } from "react";
import type { MosaicPoint, SelectionRect, VectorAnnotation } from "@/types";

export type CaptureImageSource = HTMLImageElement | HTMLCanvasElement;

export const TEXT_BOX_PAD_X = 6;
export const TEXT_BOX_PAD_Y = 4;
export const TEXT_LINE_HEIGHT = 1.25;
export const TEXT_FONT_FAMILY = '"Segoe UI", "Microsoft YaHei UI", sans-serif';

function getSourceDims(src: CaptureImageSource | null): { w: number; h: number } {
  if (!src) return { w: 0, h: 0 };
  if (src instanceof HTMLImageElement) {
    return { w: src.naturalWidth, h: src.naturalHeight };
  }
  return { w: src.width, h: src.height };
}

interface AnnotationCanvasProps {
  selection: SelectionRect;
  annotations: VectorAnnotation[];
  draft: VectorAnnotation | null;
  sourceCanvas: CaptureImageSource | null;
  editingTextId?: string | null;
}

interface PixelGridEntry {
  canvas: HTMLCanvasElement;
  cols: number;
  rows: number;
  step: number;
}

let mosaicSourceScratch: HTMLCanvasElement | null = null;
function getMosaicSourceScratch(w: number, h: number): HTMLCanvasElement {
  if (!mosaicSourceScratch) {
    mosaicSourceScratch = document.createElement("canvas");
  }
  if (mosaicSourceScratch.width !== w) mosaicSourceScratch.width = w;
  if (mosaicSourceScratch.height !== h) mosaicSourceScratch.height = h;
  return mosaicSourceScratch;
}

let mosaicMaskScratch: HTMLCanvasElement | null = null;
function getMosaicMaskScratch(w: number, h: number): HTMLCanvasElement {
  if (!mosaicMaskScratch) {
    mosaicMaskScratch = document.createElement("canvas");
  }
  if (mosaicMaskScratch.width !== w) mosaicMaskScratch.width = w;
  if (mosaicMaskScratch.height !== h) mosaicMaskScratch.height = h;
  return mosaicMaskScratch;
}

let textMeasureCtx: CanvasRenderingContext2D | null = null;
function getTextMeasureContext(): CanvasRenderingContext2D | null {
  if (!textMeasureCtx) {
    const c = document.createElement("canvas");
    textMeasureCtx = c.getContext("2d");
  }
  return textMeasureCtx;
}

/**
 * Wraps user-entered annotation text (preserving explicit newlines) to match
 * the resizable text box width for both live display and final PNG export.
 */
export function wrapAnnotationText(text: string, maxWidth: number, fontSize: number): string[] {
  const ctx = getTextMeasureContext();
  const limit = Math.max(fontSize, maxWidth);
  const rawLines = text.split(/\r?\n/);
  if (!ctx) return rawLines;

  ctx.font = `600 ${fontSize}px ${TEXT_FONT_FAMILY}`;
  const out: string[] = [];

  for (const raw of rawLines) {
    if (raw.length === 0) {
      out.push("");
      continue;
    }
    let current = "";
    for (const ch of raw) {
      const candidate = current + ch;
      if (current.length > 0 && ctx.measureText(candidate).width > limit) {
        out.push(current);
        current = ch;
      } else {
        current = candidate;
      }
    }
    out.push(current);
  }

  return out;
}

/**
 * Builds a compact cols × rows area-averaged pixelated tile bitmap for the current selection
 * and block size. Cached per blockSize so live freehand brush painting runs at locked 60+ fps
 * with zero shimmering and true area-averaged RGB redaction.
 */
function getOrBuildPixelGrid(
  cache: Map<number, PixelGridEntry>,
  source: CaptureImageSource | null,
  selection: SelectionRect,
  blockSize: number
): PixelGridEntry | null {
  const step = Math.max(4, Math.round(blockSize));
  const existing = cache.get(step);
  if (existing) return existing;

  const selW = Math.max(1, Math.round(selection.w));
  const selH = Math.max(1, Math.round(selection.h));
  const cols = Math.max(1, Math.ceil(selW / step));
  const rows = Math.max(1, Math.ceil(selH / step));

  const tiny = document.createElement("canvas");
  tiny.width = cols;
  tiny.height = rows;
  const tctx = tiny.getContext("2d");
  if (!tctx) return null;

  const { w: srcW, h: srcH } = getSourceDims(source);
  let srcData: Uint8ClampedArray | null = null;
  let rw = 0;
  let rh = 0;

  if (source && srcW > 0 && srcH > 0) {
    const rx = Math.max(0, Math.min(srcW - 1, Math.floor(selection.x)));
    const ry = Math.max(0, Math.min(srcH - 1, Math.floor(selection.y)));
    rw = Math.max(1, Math.min(srcW - rx, selW));
    rh = Math.max(1, Math.min(srcH - ry, selH));
    const scratch = getMosaicSourceScratch(rw, rh);
    const sctx = scratch.getContext("2d", { willReadFrequently: true });
    if (sctx) {
      sctx.clearRect(0, 0, rw, rh);
      sctx.drawImage(source, rx, ry, rw, rh, 0, 0, rw, rh);
      srcData = sctx.getImageData(0, 0, rw, rh).data;
    }
  }

  const outImg = tctx.createImageData(cols, rows);
  const out = outImg.data;

  for (let row = 0; row < rows; row++) {
    const y0 = srcData ? Math.min(rh - 1, row * step) : 0;
    const y1 = srcData ? Math.min(rh, (row + 1) * step) : 0;
    for (let col = 0; col < cols; col++) {
      const oIdx = (row * cols + col) * 4;
      if (srcData) {
        const x0 = Math.min(rw - 1, col * step);
        const x1 = Math.min(rw, (col + 1) * step);
        let sumR = 0;
        let sumG = 0;
        let sumB = 0;
        let count = 0;
        for (let py = y0; py < y1; py++) {
          let off = (py * rw + x0) * 4;
          for (let px = x0; px < x1; px++) {
            sumR += srcData[off];
            sumG += srcData[off + 1];
            sumB += srcData[off + 2];
            count++;
            off += 4;
          }
        }
        if (count > 0) {
          out[oIdx] = Math.round(sumR / count);
          out[oIdx + 1] = Math.round(sumG / count);
          out[oIdx + 2] = Math.round(sumB / count);
          out[oIdx + 3] = 255;
          continue;
        }
      }
      out[oIdx] = 71;
      out[oIdx + 1] = 85;
      out[oIdx + 2] = 105;
      out[oIdx + 3] = 255;
    }
  }

  tctx.putImageData(outImg, 0, 0);
  const entry: PixelGridEntry = { canvas: tiny, cols, rows, step };
  cache.set(step, entry);
  return entry;
}

/**
 * Draws a smooth round-capped stroke through freehand points using quadratic midpoint
 * interpolation so brush strokes glide continuously like a native paintbrush.
 */
function strokeSmoothBrush(
  ctx: CanvasRenderingContext2D,
  points: MosaicPoint[],
  brushSize: number,
  color: string
): void {
  if (points.length === 0) return;
  if (points.length === 1) {
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.arc(points[0].x, points[0].y, brushSize * 0.5, 0, Math.PI * 2);
    ctx.fill();
    return;
  }

  ctx.strokeStyle = color;
  ctx.lineWidth = brushSize;
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  ctx.beginPath();
  ctx.moveTo(points[0].x, points[0].y);
  if (points.length === 2) {
    ctx.lineTo(points[1].x, points[1].y);
  } else {
    for (let i = 1; i < points.length - 1; i++) {
      const midX = (points[i].x + points[i + 1].x) * 0.5;
      const midY = (points[i].y + points[i + 1].y) * 0.5;
      ctx.quadraticCurveTo(points[i].x, points[i].y, midX, midY);
    }
    const last = points[points.length - 1];
    ctx.lineTo(last.x, last.y);
  }
  ctx.stroke();
}

function drawAnnotationsOnCanvas(
  ctx: CanvasRenderingContext2D,
  width: number,
  height: number,
  sourceCanvas: CaptureImageSource | null,
  selection: SelectionRect,
  items: VectorAnnotation[],
  pixelGridCache: Map<number, PixelGridEntry>,
  opts?: {
    draftId?: string | null;
    editingTextId?: string | null;
  }
): void {
  for (const item of items) {
    if (item.type === "mosaic") {
      ctx.save();
      ctx.beginPath();
      ctx.rect(0, 0, width, height);
      ctx.clip();
      ctx.globalAlpha = 1;

      if (item.style === "solid") {
        if (item.mode === "brush") {
          strokeSmoothBrush(ctx, item.points ?? [], item.brushSize, item.color);
        } else {
          const x = item.w < 0 ? item.x + item.w : item.x;
          const y = item.h < 0 ? item.y + item.h : item.y;
          const w = Math.abs(item.w);
          const h = Math.abs(item.h);
          if (w >= 1 && h >= 1) {
            const ix = Math.floor(x);
            const iy = Math.floor(y);
            const iw = Math.max(1, Math.ceil(x + w) - ix);
            const ih = Math.max(1, Math.ceil(y + h) - iy);
            ctx.fillStyle = item.color;
            ctx.fillRect(ix, iy, iw, ih);
          }
          if (opts?.draftId === item.id && w > 2 && h > 2) {
            ctx.strokeStyle = "#38BDF8";
            ctx.lineWidth = 1.5;
            ctx.setLineDash([4, 3]);
            ctx.strokeRect(x, y, w, h);
          }
        }
      } else {
        const grid = getOrBuildPixelGrid(pixelGridCache, sourceCanvas, selection, item.blockSize);
        if (grid) {
          if (item.mode === "brush") {
            const pts = item.points ?? [];
            if (pts.length > 0) {
              const pad = Math.ceil(item.brushSize * 0.5) + 4;
              let minX = pts[0].x;
              let maxX = pts[0].x;
              let minY = pts[0].y;
              let maxY = pts[0].y;
              for (let i = 1; i < pts.length; i++) {
                const p = pts[i];
                if (p.x < minX) minX = p.x;
                if (p.x > maxX) maxX = p.x;
                if (p.y < minY) minY = p.y;
                if (p.y > maxY) maxY = p.y;
              }
              const bx0 = Math.max(0, Math.floor(minX - pad));
              const by0 = Math.max(0, Math.floor(minY - pad));
              const bx1 = Math.min(width, Math.ceil(maxX + pad));
              const by1 = Math.min(height, Math.ceil(maxY + pad));
              const bw = bx1 - bx0;
              const bh = by1 - by0;
              if (bw > 0 && bh > 0) {
                const maskCanvas = getMosaicMaskScratch(bw, bh);
                const mctx = maskCanvas.getContext("2d");
                if (mctx) {
                  mctx.save();
                  mctx.clearRect(0, 0, bw, bh);
                  mctx.translate(-bx0, -by0);
                  mctx.globalCompositeOperation = "source-over";
                  strokeSmoothBrush(mctx, pts, item.brushSize, "#000000");
                  mctx.globalCompositeOperation = "source-in";
                  mctx.imageSmoothingEnabled = false;
                  mctx.drawImage(
                    grid.canvas,
                    0,
                    0,
                    grid.cols,
                    grid.rows,
                    0,
                    0,
                    grid.cols * grid.step,
                    grid.rows * grid.step
                  );
                  mctx.restore();
                  ctx.drawImage(maskCanvas, bx0, by0);
                }
              }
            }
          } else {
            const x = item.w < 0 ? item.x + item.w : item.x;
            const y = item.h < 0 ? item.y + item.h : item.y;
            const w = Math.abs(item.w);
            const h = Math.abs(item.h);
            if (w >= 2 && h >= 2) {
              const ix = Math.floor(x);
              const iy = Math.floor(y);
              const iw = Math.max(1, Math.ceil(x + w) - ix);
              const ih = Math.max(1, Math.ceil(y + h) - iy);
              ctx.save();
              ctx.beginPath();
              ctx.rect(ix, iy, iw, ih);
              ctx.clip();
              ctx.imageSmoothingEnabled = false;
              ctx.drawImage(
                grid.canvas,
                0,
                0,
                grid.cols,
                grid.rows,
                0,
                0,
                grid.cols * grid.step,
                grid.rows * grid.step
              );
              ctx.restore();
            }
            if (opts?.draftId === item.id && w > 2 && h > 2) {
              ctx.strokeStyle = "#38BDF8";
              ctx.lineWidth = 1.5;
              ctx.setLineDash([4, 3]);
              ctx.strokeRect(x, y, w, h);
            }
          }
        }
      }

      ctx.restore();
    } else if (item.type === "rect") {
      const x = item.w < 0 ? item.x + item.w : item.x;
      const y = item.h < 0 ? item.y + item.h : item.y;
      ctx.save();
      ctx.strokeStyle = item.color;
      ctx.lineWidth = item.strokeWidth;
      ctx.beginPath();
      ctx.roundRect(x, y, Math.abs(item.w), Math.abs(item.h), 4);
      ctx.stroke();
      ctx.restore();
    } else if (item.type === "arrow") {
      const angle = Math.atan2(item.y2 - item.y1, item.x2 - item.x1);
      const headLen = Math.max(12, item.strokeWidth * 4.2);
      ctx.save();
      ctx.strokeStyle = item.color;
      ctx.fillStyle = item.color;
      ctx.lineWidth = item.strokeWidth;
      ctx.lineCap = "round";
      ctx.beginPath();
      ctx.moveTo(item.x1, item.y1);
      ctx.lineTo(item.x2, item.y2);
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(item.x2, item.y2);
      ctx.lineTo(
        item.x2 - headLen * Math.cos(angle - Math.PI / 6),
        item.y2 - headLen * Math.sin(angle - Math.PI / 6)
      );
      ctx.lineTo(
        item.x2 - headLen * Math.cos(angle + Math.PI / 6),
        item.y2 - headLen * Math.sin(angle + Math.PI / 6)
      );
      ctx.closePath();
      ctx.fill();
      ctx.restore();
    } else if (item.type === "text") {
      if (opts?.editingTextId && item.id === opts.editingTextId) continue;
      const innerW = Math.max(item.fontSize, item.width - TEXT_BOX_PAD_X * 2);
      const lines = wrapAnnotationText(item.text, innerW, item.fontSize);
      const lineHeightPx = item.fontSize * TEXT_LINE_HEIGHT;
      ctx.save();
      ctx.font = `600 ${item.fontSize}px ${TEXT_FONT_FAMILY}`;
      ctx.textBaseline = "top";
      ctx.lineWidth = 2;
      ctx.strokeStyle = "rgba(0,0,0,0.45)";
      ctx.fillStyle = item.color;
      lines.forEach((line, idx) => {
        const lx = item.x + TEXT_BOX_PAD_X;
        const ly = item.y + TEXT_BOX_PAD_Y + idx * lineHeightPx;
        if (line) {
          ctx.strokeText(line, lx, ly);
          ctx.fillText(line, lx, ly);
        }
      });
      ctx.restore();
    }
  }
}

/**
 * High-FPS 2D canvas annotation layer rendered directly over the captured region.
 * Shares the exact rendering pipeline as exportSelectionPng so live preview and
 * final exported PNG are pixel-for-pixel identical.
 */
export const AnnotationCanvas: React.FC<AnnotationCanvasProps> = React.memo(({
  selection,
  annotations,
  draft,
  sourceCanvas,
  editingTextId,
}) => {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  const pixelGridCache = useMemo(
    () => new Map<number, PixelGridEntry>(),
    [sourceCanvas, selection.x, selection.y, selection.w, selection.h]
  );

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const w = Math.max(1, Math.round(selection.w));
    const h = Math.max(1, Math.round(selection.h));
    if (canvas.width !== w) canvas.width = w;
    if (canvas.height !== h) canvas.height = h;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    ctx.clearRect(0, 0, w, h);
    const items = draft ? [...annotations, draft] : annotations;
    if (items.length === 0) return;

    drawAnnotationsOnCanvas(ctx, w, h, sourceCanvas, selection, items, pixelGridCache, {
      draftId: draft?.id ?? null,
      editingTextId: editingTextId ?? null,
    });
  }, [selection, annotations, draft, sourceCanvas, editingTextId, pixelGridCache]);

  return (
    <canvas
      ref={canvasRef}
      className="pointer-events-none absolute inset-0 block h-full w-full"
    />
  );
});

/**
 * Permanently rasterizes and flattens the cropped screenshot + all annotations (including
 * destructive pixel/solid mosaic redactions) into single-layer PNG bytes with zero original
 * pixel data preserved beneath mosaicked regions.
 */
export async function exportSelectionPng(
  sourceCanvas: CaptureImageSource,
  selection: SelectionRect,
  annotations: VectorAnnotation[]
): Promise<Uint8Array> {
  const out = document.createElement("canvas");
  out.width = Math.max(1, Math.round(selection.w));
  out.height = Math.max(1, Math.round(selection.h));
  const ctx = out.getContext("2d")!;

  ctx.drawImage(
    sourceCanvas,
    selection.x,
    selection.y,
    selection.w,
    selection.h,
    0,
    0,
    out.width,
    out.height
  );

  if (annotations.length > 0) {
    const exportGridCache = new Map<number, PixelGridEntry>();
    drawAnnotationsOnCanvas(
      ctx,
      out.width,
      out.height,
      sourceCanvas,
      selection,
      annotations,
      exportGridCache
    );
  }

  const blob = await new Promise<Blob | null>((resolve) => out.toBlob(resolve, "image/png"));
  if (!blob) throw new Error("Failed to encode selection PNG");
  return new Uint8Array(await blob.arrayBuffer());
}
