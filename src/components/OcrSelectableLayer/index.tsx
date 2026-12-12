import React, { useEffect, useRef, useState } from "react";
import type { OcrLine, OcrResult } from "@/types";

interface OcrSelectableLayerProps {
  result: OcrResult;
  selectedIds: Set<string>;
  onChangeSelected: (next: Set<string>) => void;
  onQuickCopyLine?: (line: OcrLine) => void;
}

interface Marquee {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

/**
 * WeChat-style in-place OCR overlay aligned 1:1 over source screenshot pixels.
 * Supports click-to-toggle, rubber-band drag multi-select, and double-click quick copy.
 */
export const OcrSelectableLayer: React.FC<OcrSelectableLayerProps> = ({
  result,
  selectedIds,
  onChangeSelected,
  onQuickCopyLine,
}) => {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [marquee, setMarquee] = useState<Marquee | null>(null);

  const imgW = Math.max(1, result.imageWidth);
  const imgH = Math.max(1, result.imageHeight);

  const onMouseDown = (e: React.MouseEvent) => {
    if (e.button !== 0 || (e.target as HTMLElement).closest("[data-ocr-line]")) return;
    e.stopPropagation();
    const rect = containerRef.current?.getBoundingClientRect();
    if (!rect) return;
    const x = e.clientX - rect.left;
    const y = e.clientY - rect.top;
    setMarquee({ x1: x, y1: y, x2: x, y2: y });
  };

  const onMouseMove = (e: React.MouseEvent) => {
    if (!marquee) return;
    e.stopPropagation();
    const rect = containerRef.current?.getBoundingClientRect();
    if (!rect) return;
    const x = Math.max(0, Math.min(rect.width, e.clientX - rect.left));
    const y = Math.max(0, Math.min(rect.height, e.clientY - rect.top));
    const nextMarquee = { ...marquee, x2: x, y2: y };
    setMarquee(nextMarquee);

    // Live hit-test intersecting OCR lines
    const mLeft = Math.min(nextMarquee.x1, nextMarquee.x2);
    const mRight = Math.max(nextMarquee.x1, nextMarquee.x2);
    const mTop = Math.min(nextMarquee.y1, nextMarquee.y2);
    const mBottom = Math.max(nextMarquee.y1, nextMarquee.y2);

    const hits = new Set<string>();
    for (const line of result.rawLines) {
      const lx1 = (line.bbox.x / imgW) * rect.width;
      const ly1 = (line.bbox.y / imgH) * rect.height;
      const lx2 = ((line.bbox.x + line.bbox.width) / imgW) * rect.width;
      const ly2 = ((line.bbox.y + line.bbox.height) / imgH) * rect.height;
      const intersects = !(lx2 < mLeft || lx1 > mRight || ly2 < mTop || ly1 > mBottom);
      if (intersects) hits.add(line.id);
    }
    onChangeSelected(hits);
  };

  const onMouseUp = (e?: React.MouseEvent) => {
    if (!marquee) return;
    e?.stopPropagation();
    const moved = Math.hypot(marquee.x2 - marquee.x1, marquee.y2 - marquee.y1);
    if (moved < 5) {
      onChangeSelected(new Set());
    }
    setMarquee(null);
  };

  useEffect(() => {
    if (!marquee) return;
    const handleWinUp = () => {
      const moved = Math.hypot(marquee.x2 - marquee.x1, marquee.y2 - marquee.y1);
      if (moved < 5) {
        onChangeSelected(new Set());
      }
      setMarquee(null);
    };
    window.addEventListener("mouseup", handleWinUp);
    return () => window.removeEventListener("mouseup", handleWinUp);
  }, [marquee, onChangeSelected]);

  const toggleLine = (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    const next = new Set(selectedIds);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    onChangeSelected(next);
  };

  return (
    <div
      ref={containerRef}
      data-capture-ui
      data-pin-ui
      onMouseDown={onMouseDown}
      onMouseMove={onMouseMove}
      onMouseUp={onMouseUp}
      className="absolute inset-0 z-30 cursor-text bg-[#001228]/8"
    >
      {result.rawLines.map((line) => {
        const selected = selectedIds.has(line.id);
        return (
          <div
            key={line.id}
            data-ocr-line
            title={line.text}
            onClick={(e) => toggleLine(line.id, e)}
            onDoubleClick={(e) => {
              e.stopPropagation();
              onQuickCopyLine?.(line);
            }}
            style={{
              left: `${(line.bbox.x / imgW) * 100}%`,
              top: `${(line.bbox.y / imgH) * 100}%`,
              width: `${(line.bbox.width / imgW) * 100}%`,
              height: `${(line.bbox.height / imgH) * 100}%`,
            }}
            className={`absolute cursor-pointer rounded-[3px] border-[1.5px] transition-colors ${
              selected
                ? "border-[#0067C0] bg-[#0067C0]/28 shadow-[0_0_0_2px_rgba(0,103,192,0.16)]"
                : "border-[#38BDF8]/70 bg-[#38BDF8]/10 hover:border-[#0067C0] hover:bg-[#0067C0]/20"
            }`}
          />
        );
      })}

      {/* Rubber-band Drag Selection Marquee */}
      {marquee && (
        <div
          style={{
            left: Math.min(marquee.x1, marquee.x2),
            top: Math.min(marquee.y1, marquee.y2),
            width: Math.abs(marquee.x2 - marquee.x1),
            height: Math.abs(marquee.y2 - marquee.y1),
          }}
          className="pointer-events-none absolute border border-[#38BDF8] bg-[#38BDF8]/15"
        />
      )}
    </div>
  );
};
