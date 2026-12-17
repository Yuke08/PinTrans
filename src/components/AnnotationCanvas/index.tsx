import React, { useMemo } from "react";
import type { SelectionRect, VectorAnnotation } from "@/types";

export type CaptureImageSource = HTMLImageElement | HTMLCanvasElement;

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
}

let mosaicScratchCanvas: HTMLCanvasElement | null = null;
function getMosaicScratchContext(w: number, h: number): CanvasRenderingContext2D | null {
  if (!mosaicScratchCanvas) {
    mosaicScratchCanvas = document.createElement("canvas");
  }
  if (mosaicScratchCanvas.width !== w) mosaicScratchCanvas.width = w;
  if (mosaicScratchCanvas.height !== h) mosaicScratchCanvas.height = h;
  return mosaicScratchCanvas.getContext("2d", { willReadFrequently: true });
}

/**
 * Non-destructive vector annotation layer rendered above the captured region.
 * Never mutates underlying pixels so OCR / Translation always reads raw image data.
 */
export const AnnotationCanvas: React.FC<AnnotationCanvasProps> = React.memo(({
  selection,
  annotations,
  draft,
  sourceCanvas,
}) => {
  const all = useMemo(
    () => (draft ? [...annotations, draft] : annotations),
    [annotations, draft]
  );

  // Cache sampled mosaic blocks per committed annotation to avoid re-sampling during mousemove
  const mosaicCache = useMemo(() => {
    const map = new Map<string, MosaicBlock[]>();
    for (const item of all) {
      if (item.type === "mosaic") {
        const x = item.w < 0 ? item.x + item.w : item.x;
        const y = item.h < 0 ? item.y + item.h : item.y;
        const w = Math.abs(item.w);
        const h = Math.abs(item.h);
        map.set(item.id, buildMosaicBlocksFast(sourceCanvas, selection, x, y, w, h, item.blockSize));
      }
    }
    return map;
  }, [all, sourceCanvas, selection]);

  return (
    <svg
      className="pointer-events-none absolute inset-0 h-full w-full"
      viewBox={`0 0 ${selection.w} ${selection.h}`}
      fill="none"
    >
      {all.map((item) => {
        if (item.type === "rect") {
          const x = item.w < 0 ? item.x + item.w : item.x;
          const y = item.h < 0 ? item.y + item.h : item.y;
          const w = Math.abs(item.w);
          const h = Math.abs(item.h);
          return (
            <rect
              key={item.id}
              x={x}
              y={y}
              width={w}
              height={h}
              rx={4}
              stroke={item.color}
              strokeWidth={item.strokeWidth}
            />
          );
        }

        if (item.type === "arrow") {
          const dx = item.x2 - item.x1;
          const dy = item.y2 - item.y1;
          const angle = Math.atan2(dy, dx);
          const headLen = Math.max(12, item.strokeWidth * 4.2);
          const p1x = item.x2 - headLen * Math.cos(angle - Math.PI / 6);
          const p1y = item.y2 - headLen * Math.sin(angle - Math.PI / 6);
          const p2x = item.x2 - headLen * Math.cos(angle + Math.PI / 6);
          const p2y = item.y2 - headLen * Math.sin(angle + Math.PI / 6);
          return (
            <g key={item.id}>
              <line
                x1={item.x1}
                y1={item.y1}
                x2={item.x2}
                y2={item.y2}
                stroke={item.color}
                strokeWidth={item.strokeWidth}
                strokeLinecap="round"
              />
              <polygon
                points={`${item.x2},${item.y2} ${p1x},${p1y} ${p2x},${p2y}`}
                fill={item.color}
              />
            </g>
          );
        }

        if (item.type === "mosaic") {
          const blocks = mosaicCache.get(item.id) ?? [];
          const mx = item.w < 0 ? item.x + item.w : item.x;
          const my = item.h < 0 ? item.y + item.h : item.y;
          const mw = Math.abs(item.w);
          const mh = Math.abs(item.h);
          const isDraft = draft?.id === item.id;
          return (
            <g key={item.id}>
              {blocks.map((b, idx) => (
                <rect key={idx} x={b.x} y={b.y} width={b.w} height={b.h} fill={b.fill} />
              ))}
              {isDraft && mw > 2 && mh > 2 && (
                <rect
                  x={mx}
                  y={my}
                  width={mw}
                  height={mh}
                  stroke="#38BDF8"
                  strokeWidth={1.5}
                  strokeDasharray="4 3"
                />
              )}
            </g>
          );
        }

        if (item.type === "text") {
          return (
            <text
              key={item.id}
              x={item.x}
              y={item.y}
              fill={item.color}
              fontSize={item.fontSize}
              fontWeight={600}
              dominantBaseline="hanging"
              fontFamily="Segoe UI, Microsoft YaHei UI, sans-serif"
              style={{ paintOrder: "stroke", stroke: "rgba(0,0,0,0.55)", strokeWidth: 2.5 }}
            >
              {item.text}
            </text>
          );
        }

        return null;
      })}
    </svg>
  );
});

interface MosaicBlock {
  x: number;
  y: number;
  w: number;
  h: number;
  fill: string;
}

/**
 * Samples ONLY the mosaic bounding box via a tiny offscreen canvas and computes true
 * area-averaged RGB blocks so ClearType text strokes are cleanly redacted without
 * single-pixel color-fringe glitches.
 */
export function buildMosaicBlocksFast(
  source: CaptureImageSource | null,
  selection: SelectionRect,
  x: number,
  y: number,
  w: number,
  h: number,
  blockSize: number
): MosaicBlock[] {
  const blocks: MosaicBlock[] = [];
  if (w < 2 || h < 2) return blocks;
  const step = Math.max(12, Math.round(blockSize));
  const { w: srcW, h: srcH } = getSourceDims(source);

  let imgData: ImageData | null = null;
  let rw = 0;
  let rh = 0;

  if (source && srcW > 0 && srcH > 0) {
    const rx = Math.max(0, Math.min(srcW - 1, Math.floor(selection.x + x)));
    const ry = Math.max(0, Math.min(srcH - 1, Math.floor(selection.y + y)));
    rw = Math.max(1, Math.min(srcW - rx, Math.ceil(w)));
    rh = Math.max(1, Math.min(srcH - ry, Math.ceil(h)));
    const scratchCtx = getMosaicScratchContext(rw, rh);
    if (scratchCtx) {
      scratchCtx.clearRect(0, 0, rw, rh);
      scratchCtx.drawImage(source, rx, ry, rw, rh, 0, 0, rw, rh);
      imgData = scratchCtx.getImageData(0, 0, rw, rh);
    }
  }

  for (let by = y; by < y + h; by += step) {
    for (let bx = x; bx < x + w; bx += step) {
      const bw = Math.min(step, x + w - bx);
      const bh = Math.min(step, y + h - by);
      let fill = "#475569";
      if (imgData) {
        const lx0 = Math.max(0, Math.min(rw - 1, Math.floor(bx - x)));
        const ly0 = Math.max(0, Math.min(rh - 1, Math.floor(by - y)));
        const lx1 = Math.max(lx0 + 1, Math.min(rw, Math.ceil(bx - x + bw)));
        const ly1 = Math.max(ly0 + 1, Math.min(rh, Math.ceil(by - y + bh)));
        const data = imgData.data;
        let sumR = 0;
        let sumG = 0;
        let sumB = 0;
        let count = 0;
        for (let py = ly0; py < ly1; py++) {
          let rowOff = (py * rw + lx0) * 4;
          for (let px = lx0; px < lx1; px++) {
            sumR += data[rowOff];
            sumG += data[rowOff + 1];
            sumB += data[rowOff + 2];
            count++;
            rowOff += 4;
          }
        }
        if (count > 0) {
          fill = `rgb(${Math.round(sumR / count)},${Math.round(sumG / count)},${Math.round(sumB / count)})`;
        }
      }
      blocks.push({ x: bx, y: by, w: bw + 0.6, h: bh + 0.6, fill });
    }
  }
  return blocks;
}

/**
 * Composites raw cropped screenshot pixels + independent vector annotations into final PNG bytes.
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

  for (const item of annotations) {
    if (item.type === "mosaic") {
      const x = item.w < 0 ? item.x + item.w : item.x;
      const y = item.h < 0 ? item.y + item.h : item.y;
      const w = Math.abs(item.w);
      const h = Math.abs(item.h);
      const blocks = buildMosaicBlocksFast(sourceCanvas, selection, x, y, w, h, item.blockSize);
      for (const b of blocks) {
        ctx.fillStyle = b.fill;
        ctx.fillRect(b.x, b.y, b.w, b.h);
      }
    } else if (item.type === "rect") {
      const x = item.w < 0 ? item.x + item.w : item.x;
      const y = item.h < 0 ? item.y + item.h : item.y;
      ctx.strokeStyle = item.color;
      ctx.lineWidth = item.strokeWidth;
      ctx.beginPath();
      ctx.roundRect(x, y, Math.abs(item.w), Math.abs(item.h), 4);
      ctx.stroke();
    } else if (item.type === "arrow") {
      const angle = Math.atan2(item.y2 - item.y1, item.x2 - item.x1);
      const headLen = Math.max(12, item.strokeWidth * 4.2);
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
    } else if (item.type === "text") {
      ctx.font = `600 ${item.fontSize}px "Segoe UI", "Microsoft YaHei UI", sans-serif`;
      ctx.textBaseline = "top";
      ctx.lineWidth = 2.5;
      ctx.strokeStyle = "rgba(0,0,0,0.55)";
      ctx.strokeText(item.text, item.x, item.y);
      ctx.fillStyle = item.color;
      ctx.fillText(item.text, item.x, item.y);
    }
  }

  const blob = await new Promise<Blob | null>((resolve) => out.toBlob(resolve, "image/png"));
  if (!blob) throw new Error("Failed to encode selection PNG");
  return new Uint8Array(await blob.arrayBuffer());
}
