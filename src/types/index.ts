export interface ShortcutConfig {
  capture: string;
  captureTranslate: string;
  captureOcr: string;
}

export interface AppSettings {
  theme: "system" | "light" | "dark";
  language: "zh-CN" | "en-US";
  autostart: boolean;
  autoCheckUpdate: boolean;
  smartWindowDetect: boolean;
  showMagnifier: boolean;
  shortcuts: ShortcutConfig;
  ocrEngine: "paddle" | "wechat";
  translateProvider: "free" | "llm" | "classic";
  llmPreset: "deepseek" | "openai" | "gemini" | "qwen" | "ollama";
  llmBaseUrl: string;
  llmModel: string;
  llmSystemPrompt: string;
  classicProvider: "deepl" | "tencent" | "baidu" | "youdao";
}

export const DEFAULT_SETTINGS: AppSettings = {
  theme: "dark",
  language: "zh-CN",
  autostart: false,
  autoCheckUpdate: true,
  smartWindowDetect: true,
  showMagnifier: true,
  shortcuts: {
    capture: "F1",
    captureTranslate: "Alt+F1",
    captureOcr: "Ctrl+Shift+O",
  },
  ocrEngine: "paddle",
  translateProvider: "free",
  llmPreset: "deepseek",
  llmBaseUrl: "https://api.deepseek.com/v1",
  llmModel: "deepseek-chat",
  llmSystemPrompt: "",
  classicProvider: "deepl",
};

export interface MonitorInfo {
  x: number;
  y: number;
  width: number;
  height: number;
  scaleFactor: number;
  isPrimary: boolean;
}

export interface DetectedWindow {
  hwnd: number;
  title: string;
  x: number;
  y: number;
  width: number;
  height: number;
  children?: DetectedWindow[];
}

export interface CaptureMetadata {
  sessionId: string;
  mode: "normal" | "translate" | "ocr";
  width: number;
  height: number;
  originX: number;
  originY: number;
  primaryScale: number;
  cursorX?: number;
  cursorY?: number;
  sharedBufferGen?: number | null;
  monitors: MonitorInfo[];
  windows: DetectedWindow[];
}

export interface PinMeta {
  id: string;
  width: number;
  height: number;
  hasTranslated: boolean;
}

export type AnnotationTool = "none" | "rect" | "arrow" | "mosaic" | "text";

export interface RectAnnotation {
  id: string;
  type: "rect";
  x: number;
  y: number;
  w: number;
  h: number;
  color: string;
  strokeWidth: number;
}

export interface ArrowAnnotation {
  id: string;
  type: "arrow";
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  color: string;
  strokeWidth: number;
}

export type MosaicMode = "rect" | "brush";
export type MosaicStyle = "pixel" | "solid";

export interface MosaicPoint {
  x: number;
  y: number;
}

export interface MosaicAnnotation {
  id: string;
  type: "mosaic";
  mode: MosaicMode;
  style: MosaicStyle;
  x: number;
  y: number;
  w: number;
  h: number;
  blockSize: number;
  brushSize: number;
  color: string;
  points?: MosaicPoint[];
}

export interface TextAnnotation {
  id: string;
  type: "text";
  x: number;
  y: number;
  width: number;
  height: number;
  text: string;
  color: string;
  fontSize: number;
}

export type VectorAnnotation =
  | RectAnnotation
  | ArrowAnnotation
  | MosaicAnnotation
  | TextAnnotation;

export interface SelectionRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface BBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface OcrLine {
  id: string;
  text: string;
  confidence: number;
  quad: [[number, number], [number, number], [number, number], [number, number]];
  bbox: BBox;
}

export interface OcrParagraph {
  id: string;
  text: string;
  lineIds: string[];
  bbox: BBox;
  avgLineHeight: number;
  bgColor: [number, number, number];
  fgColor: [number, number, number];
  isComplexBg: boolean;
}

export interface OcrResult {
  imageWidth: number;
  imageHeight: number;
  detectedLang: string;
  engineUsed: string;
  fallbackNotice?: string | null;
  elapsedMs: number;
  paragraphs: OcrParagraph[];
  rawLines: OcrLine[];
}

export interface WeChatOcrStatus {
  detected: boolean;
  runnable: boolean;
  source: "standalone" | "bundled" | "local-v3" | "local-v4" | null;
  version: string | null;
  ocrPath: string | null;
  mmmojoPath: string | null;
  note: string;
}

export interface WeChatOcrDownloadProgress {
  percent: number;
  currentFile: string;
  fileIndex: number;
  totalFiles: number;
  downloadedBytes: number;
  totalBytes: number;
  status: "downloading" | "verifying" | "done" | "error";
  error?: string | null;
}

export interface OcrModelInfo {
  id: string;
  name: string;
  filename: string;
  sizeLabel: string;
  builtIn: boolean;
  installed: boolean;
  sha256: string | null;
}

export interface ModelDownloadProgress {
  modelId: string;
  percent: number;
  downloadedBytes: number;
  totalBytes: number;
  status: "downloading" | "verifying" | "done" | "error";
  error?: string | null;
}

export interface TranslatedParagraph {
  id: string;
  original: string;
  translated: string;
  x: number;
  y: number;
  width: number;
  height: number;
  avgLineHeight: number;
  bgColor: [number, number, number];
  fgColor: [number, number, number];
  isComplexBg: boolean;
}

export interface InPlaceTranslateResult {
  imageWidth: number;
  imageHeight: number;
  sourceLang: string;
  targetLang: string;
  providerUsed: string;
  elapsedMs: number;
  ocr: OcrResult;
  blocks: TranslatedParagraph[];
}

export interface TranslateTestOutput {
  translated: string;
  providerUsed: string;
  elapsedMs: number;
}

export interface UpdateCheckResult {
  currentVersion: string;
  latestVersion: string;
  tagName: string;
  releaseName: string;
  hasUpdate: boolean;
  publishedAt: string | null;
  releaseNotes: string;
  releaseUrl: string;
  assetName: string | null;
  assetSize: number | null;
  downloadUrl: string | null;
  checkedAt: number;
}

export interface UpdateDownloadProgress {
  percent: number;
  downloadedBytes: number;
  totalBytes: number;
  status: "downloading" | "verifying" | "launching" | "done" | "error";
  error?: string | null;
}
