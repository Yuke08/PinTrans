import { invoke } from "@tauri-apps/api/core";
import type {
  AppSettings,
  CaptureMetadata,
  InPlaceTranslateResult,
  OcrModelInfo,
  OcrResult,
  PinMeta,
  TranslateTestOutput,
  UpdateCheckResult,
  WeChatOcrStatus,
} from "@/types";

export const isTauri = (): boolean =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

function uint8ToBase64(bytes: Uint8Array): string {
  if (bytes.length === 0) return "";
  const chunkSize = 0x4000;
  const parts: string[] = [];
  for (let i = 0; i < bytes.length; i += chunkSize) {
    parts.push(String.fromCharCode(...bytes.subarray(i, i + chunkSize)));
  }
  return btoa(parts.join(""));
}

export async function triggerCapture(
  mode: "normal" | "translate" | "ocr" = "normal"
): Promise<void> {
  if (!isTauri()) return;
  await invoke("trigger_capture", { mode });
}

export async function dismissCapture(): Promise<void> {
  if (!isTauri()) return;
  await invoke("dismiss_capture");
}

export async function notifyCaptureReady(sessionId?: string): Promise<void> {
  if (!isTauri()) return;
  await invoke("capture_frame_ready", { sessionId: sessionId ?? null });
}

export async function notifyCaptureOverlayMounted(): Promise<void> {
  if (!isTauri()) return;
  await invoke("capture_overlay_mounted");
}

export async function notifyCapturePrewarmDone(): Promise<void> {
  if (!isTauri()) return;
  await invoke("capture_prewarm_done");
}

export async function notifyPinStandbyReady(label: string): Promise<void> {
  if (!isTauri()) return;
  await invoke("pin_standby_ready", { label });
}

export async function notifyPinFrameReady(id: string): Promise<void> {
  if (!isTauri()) return;
  await invoke("pin_frame_ready", { id });
}

export function getCaptureImageUrl(sessionId: string): string {
  return `http://pintrans.localhost/capture/${encodeURIComponent(sessionId)}.bmp`;
}

export function getPinImageUrl(
  id: string,
  variant: "original" | "translated" = "original",
  cacheBust?: number
): string {
  const qs = cacheBust ? `?v=${cacheBust}` : "";
  return `http://pintrans.localhost/pin/${encodeURIComponent(id)}/${variant}.png${qs}`;
}

export async function showPinContextMenu(
  id: string,
  hasTranslated: boolean,
  lang: "zh-CN" | "en-US"
): Promise<void> {
  if (!isTauri()) return;
  await invoke("show_pin_context_menu", { id, hasTranslated, lang });
}

export async function getCaptureSession(): Promise<CaptureMetadata | null> {
  if (!isTauri()) return null;
  return invoke<CaptureMetadata | null>("get_capture_session");
}

export async function getCaptureImageBytes(): Promise<Uint8Array> {
  const buf = await invoke<ArrayBuffer>("get_capture_image");
  return new Uint8Array(buf);
}

export async function createPin(params: {
  pngBytes: Uint8Array;
  translatedPngBytes?: Uint8Array;
  x: number;
  y: number;
  width: number;
  height: number;
}): Promise<string> {
  return invoke<string>("create_pin", {
    pngBase64: uint8ToBase64(params.pngBytes),
    translatedPngBase64: params.translatedPngBytes
      ? uint8ToBase64(params.translatedPngBytes)
      : null,
    x: Math.round(params.x),
    y: Math.round(params.y),
    width: Math.round(params.width),
    height: Math.round(params.height),
  });
}

export async function getPinMeta(id: string): Promise<PinMeta> {
  return invoke<PinMeta>("get_pin_meta", { id });
}

export async function getPinImageBytes(
  id: string,
  variant: "original" | "translated" = "original"
): Promise<Uint8Array> {
  const buf = await invoke<ArrayBuffer>("get_pin_image", { id, variant });
  return new Uint8Array(buf);
}

export async function closePin(id: string): Promise<void> {
  if (!isTauri()) return;
  await invoke("close_pin", { id });
}

export async function createPinFromCapture(rect: {
  x: number;
  y: number;
  width: number;
  height: number;
}): Promise<string> {
  return invoke<string>("create_pin_from_capture", {
    x: Math.round(rect.x),
    y: Math.round(rect.y),
    width: Math.round(rect.width),
    height: Math.round(rect.height),
  });
}

export async function copyCaptureRegion(rect: {
  x: number;
  y: number;
  width: number;
  height: number;
}): Promise<void> {
  if (!isTauri()) return;
  await invoke("copy_capture_region", {
    x: Math.round(rect.x),
    y: Math.round(rect.y),
    width: Math.round(rect.width),
    height: Math.round(rect.height),
  });
}

export async function saveCaptureRegion(
  path: string,
  rect: {
    x: number;
    y: number;
    width: number;
    height: number;
  }
): Promise<void> {
  if (!isTauri()) return;
  await invoke("save_capture_region", {
    path,
    x: Math.round(rect.x),
    y: Math.round(rect.y),
    width: Math.round(rect.width),
    height: Math.round(rect.height),
  });
}

export async function copyImageToClipboard(pngBytes: Uint8Array): Promise<void> {
  if (!isTauri()) return;
  // Pass raw binary bytes directly via Tauri v2 InvokeBody::Raw (zero Base64 overhead)
  await invoke("copy_image_clipboard_raw", pngBytes);
}

export async function copyTextToClipboard(text: string): Promise<void> {
  if (!isTauri()) {
    await navigator.clipboard?.writeText(text);
    return;
  }
  await invoke("copy_text_clipboard", { text });
}

export function formatLocalSaveFilename(prefix: string = "PinTrans"): string {
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  const date = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
  const time = `${pad(now.getHours())}-${pad(now.getMinutes())}-${pad(now.getSeconds())}`;
  return `${prefix}_${date}_${time}.png`;
}

export async function pickSaveImagePath(
  defaultFilename: string,
  anchor?: { x: number; y: number }
): Promise<string | null> {
  if (!isTauri()) return null;
  return invoke<string | null>("pick_save_image_path", {
    defaultFilename,
    anchorX: anchor ? Math.round(anchor.x) : null,
    anchorY: anchor ? Math.round(anchor.y) : null,
  });
}

export async function saveImageToFile(path: string, pngBytes: Uint8Array): Promise<void> {
  if (!isTauri()) return;
  await invoke("save_image_file", { path, pngBase64: uint8ToBase64(pngBytes) });
}

export async function fetchSettings(): Promise<AppSettings | null> {
  if (!isTauri()) return null;
  return invoke<AppSettings>("get_settings");
}

export async function getShortcutErrors(): Promise<Record<string, string>> {
  if (!isTauri()) return {};
  return invoke<Record<string, string>>("get_shortcut_errors");
}

export async function persistSettings(
  settings: AppSettings
): Promise<Record<string, string>> {
  if (!isTauri()) return {};
  return invoke<Record<string, string>>("update_settings", { settings });
}

export async function runOcr(
  pngBytes: Uint8Array,
  langModel: string = "ch"
): Promise<OcrResult> {
  return invoke<OcrResult>("run_ocr", {
    pngBase64: uint8ToBase64(pngBytes),
    langModel,
  });
}

export async function runPinOcr(
  id: string,
  langModel: string = "ch"
): Promise<OcrResult> {
  return invoke<OcrResult>("run_pin_ocr", { id, langModel });
}

export async function detectWeChatOcr(): Promise<WeChatOcrStatus | null> {
  if (!isTauri()) return null;
  return invoke<WeChatOcrStatus>("detect_wechat_ocr");
}

export async function downloadWeChatOcrRuntime(
  mirror: "mirror" | "github" = "mirror"
): Promise<WeChatOcrStatus> {
  return invoke<WeChatOcrStatus>("download_wechat_ocr_runtime", { mirror });
}

export async function deleteWeChatOcrRuntime(): Promise<WeChatOcrStatus> {
  return invoke<WeChatOcrStatus>("delete_wechat_ocr_runtime");
}

export async function listOcrModels(): Promise<OcrModelInfo[]> {
  if (!isTauri()) return [];
  return invoke<OcrModelInfo[]>("list_ocr_models");
}

export async function downloadOcrModel(
  modelId: string,
  mirror: "hf-mirror" | "huggingface" = "hf-mirror"
): Promise<string> {
  return invoke<string>("download_ocr_model", { modelId, mirror });
}

export async function deleteOcrModel(modelId: string): Promise<void> {
  if (!isTauri()) return;
  await invoke("delete_ocr_model", { modelId });
}

export async function runInPlaceTranslate(params: {
  pngBytes: Uint8Array;
  targetLang?: string;
  cachedOcr?: OcrResult | null;
}): Promise<InPlaceTranslateResult> {
  return invoke<InPlaceTranslateResult>("run_inplace_translate", {
    pngBase64: uint8ToBase64(params.pngBytes),
    targetLang: params.targetLang ?? "auto",
    cachedOcr: params.cachedOcr ?? null,
  });
}

export async function runPinTranslate(
  id: string,
  targetLang: string = "auto"
): Promise<InPlaceTranslateResult> {
  return invoke<InPlaceTranslateResult>("run_pin_translate", { id, targetLang });
}

export async function updatePinTranslatedImage(
  id: string,
  translatedPngBytes: Uint8Array
): Promise<void> {
  if (!isTauri()) return;
  await invoke("update_pin_translated_image", {
    id,
    translatedPngBase64: uint8ToBase64(translatedPngBytes),
  });
}

export async function testTranslateConnection(): Promise<TranslateTestOutput> {
  return invoke<TranslateTestOutput>("test_translate_connection");
}

export async function saveSecret(keyName: string, plaintext: string): Promise<void> {
  if (!isTauri()) return;
  await invoke("save_secret", { keyName, plaintext });
}

export async function listSecrets(): Promise<string[]> {
  if (!isTauri()) return [];
  return invoke<string[]>("list_secrets");
}

export async function getAppVersion(): Promise<string> {
  if (!isTauri()) return "0.3.2";
  return invoke<string>("get_app_version");
}

export async function getCachedUpdate(): Promise<UpdateCheckResult | null> {
  if (!isTauri()) return null;
  return invoke<UpdateCheckResult | null>("get_cached_update");
}

export async function checkForUpdate(): Promise<UpdateCheckResult> {
  return invoke<UpdateCheckResult>("check_for_update");
}

export async function downloadAndInstallUpdate(params: {
  downloadUrl: string;
  assetName: string;
  expectedSize?: number | null;
}): Promise<void> {
  if (!isTauri()) return;
  await invoke("download_and_install_update", {
    downloadUrl: params.downloadUrl,
    assetName: params.assetName,
    expectedSize: params.expectedSize ?? null,
  });
}

export async function openExternalUrl(url: string): Promise<void> {
  if (!isTauri()) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }
  await invoke("open_external_url", { url });
}
