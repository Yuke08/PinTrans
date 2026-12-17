mod capture;
mod layout;
mod model_mgr;
mod ocr;
mod state;
mod system;
mod translate;
mod updater;
mod window_mgr;

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use layout::OcrResult;
use model_mgr::OcrModelInfo;
use ocr::wechat::WeChatOcrStatus;
use serde::Serialize;
use state::{AppSettings, AppState, CaptureMetadata, PinMeta};
use std::collections::HashMap;
use std::path::PathBuf;
use tauri::{
    http::{header, Response as HttpResponse, StatusCode},
    ipc::{InvokeBody, Request as IpcRequest, Response},
    AppHandle, Emitter, Manager, State, WindowEvent,
};
use tauri_plugin_autostart::ManagerExt;
use translate::InPlaceTranslateResult;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TranslateTestOutput {
    translated: String,
    provider_used: String,
    elapsed_ms: u64,
}

fn decode_b64_bytes(b64: &str) -> Result<Vec<u8>, String> {
    if b64.is_empty() {
        return Ok(Vec::new());
    }
    B64.decode(b64).map_err(|e| format!("Invalid base64 image payload: {e}"))
}

#[tauri::command]
async fn trigger_capture(app: AppHandle, mode: Option<String>) -> Result<(), String> {
    window_mgr::trigger_capture(&app, mode.unwrap_or_else(|| "normal".to_string())).await
}

#[tauri::command]
async fn dismiss_capture(app: AppHandle) {
    window_mgr::dismiss_capture(&app);
}

#[tauri::command]
async fn capture_frame_ready(app: AppHandle, session_id: Option<String>) {
    window_mgr::show_capture_window(&app, session_id.as_deref()).await;
}

#[tauri::command]
async fn pin_standby_ready(app: AppHandle, label: String) {
    window_mgr::mark_standby_pin_ready(&app, &label);
}

#[tauri::command]
async fn pin_frame_ready(app: AppHandle, id: String) {
    window_mgr::present_pin_window(&app, &id);
}

#[tauri::command]
async fn show_pin_context_menu(
    app: AppHandle,
    id: String,
    has_translated: bool,
    lang: String,
) -> Result<(), String> {
    window_mgr::show_pin_context_menu(&app, &id, has_translated, &lang)
}

#[tauri::command]
fn get_capture_session(state: State<AppState>) -> Option<CaptureMetadata> {
    state.capture.read().as_ref().map(|s| s.meta.clone())
}

#[tauri::command]
fn get_capture_image(state: State<AppState>) -> Result<Response, String> {
    let guard = state.capture.read();
    let session = guard
        .as_ref()
        .ok_or_else(|| "No active capture session".to_string())?;
    Ok(Response::new(session.bmp_bytes.clone()))
}

/// Fast path: crops directly from the in-memory Win32 capture buffer and creates a pin
/// without JS canvas.toBlob, Base64 encoding, or large IPC payloads.
#[tauri::command]
async fn create_pin_from_capture(
    app: AppHandle,
    state: State<'_, AppState>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<String, String> {
    let (origin_x, origin_y, crop_result) = {
        let guard = state.capture.read();
        let session = guard
            .as_ref()
            .ok_or_else(|| "No active capture session".to_string())?;
        (
            session.meta.origin_x,
            session.meta.origin_y,
            session.crop_region_bgr24(x, y, width, height)?,
        )
    };

    let (bgr, cw, ch, stride) = crop_result;
    let png_bytes = tokio::task::spawn_blocking(move || {
        let mut rgb = vec![0u8; (cw as usize) * (ch as usize) * 3];
        for row in 0..(ch as usize) {
            let src_row = &bgr[row * stride..row * stride + (cw as usize) * 3];
            let dst_row = &mut rgb[row * (cw as usize) * 3..(row + 1) * (cw as usize) * 3];
            for (s, d) in src_row.chunks_exact(3).zip(dst_row.chunks_exact_mut(3)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
            }
        }
        system::encode_rgb24_to_png(&rgb, cw, ch)
    })
    .await
    .map_err(|e| format!("Pin crop encode task panicked: {e}"))??;

    window_mgr::create_pin_window(
        &app,
        png_bytes,
        None,
        origin_x + x,
        origin_y + y,
        cw,
        ch,
    )
}

/// Fast path: crops directly from the in-memory Win32 capture buffer and copies CF_DIB + PNG
/// to the Windows clipboard, then dismisses the capture overlay.
#[tauri::command]
async fn copy_capture_region(
    app: AppHandle,
    state: State<'_, AppState>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<(), String> {
    let (bgr, cw, ch, stride) = {
        let guard = state.capture.read();
        let session = guard
            .as_ref()
            .ok_or_else(|| "No active capture session".to_string())?;
        session.crop_region_bgr24(x, y, width, height)?
    };

    tokio::task::spawn_blocking(move || system::copy_bgr24_region_to_clipboard(&bgr, cw, ch, stride))
        .await
        .map_err(|e| format!("Clipboard task panicked: {e}"))??;

    window_mgr::dismiss_capture(&app);
    Ok(())
}

/// Fast path: crops directly from the in-memory capture buffer and saves PNG to disk.
#[tauri::command]
async fn save_capture_region(
    state: State<'_, AppState>,
    path: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<(), String> {
    let (bgr, cw, ch, stride) = {
        let guard = state.capture.read();
        let session = guard
            .as_ref()
            .ok_or_else(|| "No active capture session".to_string())?;
        session.crop_region_bgr24(x, y, width, height)?
    };

    tokio::task::spawn_blocking(move || {
        let mut rgb = vec![0u8; (cw as usize) * (ch as usize) * 3];
        for row in 0..(ch as usize) {
            let src_row = &bgr[row * stride..row * stride + (cw as usize) * 3];
            let dst_row = &mut rgb[row * (cw as usize) * 3..(row + 1) * (cw as usize) * 3];
            for (s, d) in src_row.chunks_exact(3).zip(dst_row.chunks_exact_mut(3)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
            }
        }
        let png = system::encode_rgb24_to_png(&rgb, cw, ch)?;
        system::save_png_to_file(&path, &png)
    })
    .await
    .map_err(|e| format!("Save task panicked: {e}"))?
}

#[tauri::command]
async fn create_pin(
    app: AppHandle,
    png_base64: String,
    translated_png_base64: Option<String>,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<String, String> {
    let png_bytes = decode_b64_bytes(&png_base64)?;
    let translated_png_bytes = match translated_png_base64 {
        Some(b64) if !b64.is_empty() => Some(decode_b64_bytes(&b64)?),
        _ => None,
    };

    window_mgr::create_pin_window(
        &app,
        png_bytes,
        translated_png_bytes,
        x,
        y,
        width,
        height,
    )
}

#[tauri::command]
fn get_pin_meta(state: State<AppState>, id: String) -> Result<PinMeta, String> {
    let pins = state.pins.read();
    let pin = pins.get(&id).ok_or_else(|| "Pin not found".to_string())?;
    Ok(PinMeta {
        id: pin.id.clone(),
        width: pin.width,
        height: pin.height,
        has_translated: pin.translated_png.is_some(),
    })
}

#[tauri::command]
fn get_pin_image(
    state: State<AppState>,
    id: String,
    variant: Option<String>,
) -> Result<Response, String> {
    let pins = state.pins.read();
    let pin = pins.get(&id).ok_or_else(|| "Pin not found".to_string())?;
    let bytes = match variant.as_deref() {
        Some("translated") => pin
            .translated_png
            .as_ref()
            .unwrap_or(&pin.original_png)
            .clone(),
        _ => pin.original_png.clone(),
    };
    Ok(Response::new(bytes))
}

#[tauri::command]
async fn update_pin_translated_image(
    state: State<'_, AppState>,
    id: String,
    translated_png_base64: String,
) -> Result<(), String> {
    let translated_png_bytes = decode_b64_bytes(&translated_png_base64)?;
    let mut pins = state.pins.write();
    let pin = pins.get_mut(&id).ok_or_else(|| "Pin not found".to_string())?;
    pin.translated_png = Some(translated_png_bytes);
    Ok(())
}

#[tauri::command]
async fn close_pin(app: AppHandle, id: String) {
    window_mgr::close_pin_window(&app, &id);
}

#[tauri::command]
async fn copy_image_clipboard(png_base64: String) -> Result<(), String> {
    let png_bytes = decode_b64_bytes(&png_base64)?;
    tokio::task::spawn_blocking(move || system::copy_png_to_clipboard(&png_bytes))
        .await
        .map_err(|e| format!("Clipboard task panicked: {e}"))?
}

/// Zero-Base64 binary IPC command for copying PNG bytes directly to clipboard.
#[tauri::command]
async fn copy_image_clipboard_raw(request: IpcRequest<'_>) -> Result<(), String> {
    let png_bytes = match request.body() {
        InvokeBody::Raw(bytes) => bytes.clone(),
        InvokeBody::Json(_) => return Err("Expected raw PNG binary payload".to_string()),
    };
    tokio::task::spawn_blocking(move || system::copy_png_to_clipboard(&png_bytes))
        .await
        .map_err(|e| format!("Clipboard task panicked: {e}"))?
}

#[tauri::command]
async fn copy_text_clipboard(text: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || system::copy_text_to_clipboard(&text))
        .await
        .map_err(|e| format!("Clipboard task panicked: {e}"))?
}

#[tauri::command]
async fn save_image_file(path: String, png_base64: String) -> Result<(), String> {
    let png_bytes = decode_b64_bytes(&png_base64)?;
    tokio::task::spawn_blocking(move || system::save_png_to_file(&path, &png_bytes))
        .await
        .map_err(|e| format!("Save task panicked: {e}"))?
}

#[tauri::command]
async fn run_ocr(
    state: State<'_, AppState>,
    png_base64: String,
    lang_model: Option<String>,
) -> Result<OcrResult, String> {
    let png_bytes = decode_b64_bytes(&png_base64)?;
    let ocr = state.ocr.clone();
    let engine = state.settings.read().ocr_engine.clone();
    let model = lang_model.unwrap_or_else(|| "ch".to_string());

    tokio::task::spawn_blocking(move || ocr.recognize(&png_bytes, &engine, &model))
        .await
        .map_err(|e| format!("OCR task panicked: {e}"))?
}

#[tauri::command]
async fn run_pin_ocr(
    state: State<'_, AppState>,
    id: String,
    lang_model: Option<String>,
) -> Result<OcrResult, String> {
    let png_bytes = {
        let pins = state.pins.read();
        pins.get(&id)
            .map(|p| p.original_png.clone())
            .ok_or_else(|| "Pin not found".to_string())?
    };
    let ocr = state.ocr.clone();
    let engine = state.settings.read().ocr_engine.clone();
    let model = lang_model.unwrap_or_else(|| "ch".to_string());

    tokio::task::spawn_blocking(move || ocr.recognize(&png_bytes, &engine, &model))
        .await
        .map_err(|e| format!("Pin OCR task panicked: {e}"))?
}

#[tauri::command]
async fn run_inplace_translate(
    state: State<'_, AppState>,
    png_base64: String,
    target_lang: Option<String>,
    cached_ocr: Option<OcrResult>,
) -> Result<InPlaceTranslateResult, String> {
    let settings = state.settings.read().clone();
    let ocr_res = match cached_ocr {
        Some(existing) => existing,
        None => {
            let png_bytes = decode_b64_bytes(&png_base64)?;
            let ocr = state.ocr.clone();
            let engine = settings.ocr_engine.clone();
            tokio::task::spawn_blocking(move || ocr.recognize(&png_bytes, &engine, "ch"))
                .await
                .map_err(|e| format!("OCR task panicked: {e}"))??
        }
    };

    let target = target_lang.unwrap_or_else(|| "auto".to_string());
    translate::translate_ocr_result(ocr_res, &target, &settings).await
}

#[tauri::command]
async fn run_pin_translate(
    state: State<'_, AppState>,
    id: String,
    target_lang: Option<String>,
) -> Result<InPlaceTranslateResult, String> {
    let png_bytes = {
        let pins = state.pins.read();
        pins.get(&id)
            .map(|p| p.original_png.clone())
            .ok_or_else(|| "Pin not found".to_string())?
    };
    let settings = state.settings.read().clone();
    let ocr = state.ocr.clone();
    let engine = settings.ocr_engine.clone();

    let ocr_res = tokio::task::spawn_blocking(move || ocr.recognize(&png_bytes, &engine, "ch"))
        .await
        .map_err(|e| format!("Pin OCR task panicked: {e}"))??;

    let target = target_lang.unwrap_or_else(|| "auto".to_string());
    translate::translate_ocr_result(ocr_res, &target, &settings).await
}

#[tauri::command]
async fn test_translate_connection(
    state: State<'_, AppState>,
) -> Result<TranslateTestOutput, String> {
    let settings = state.settings.read().clone();
    let sample = vec!["Zero-latency screenshot translation works!".to_string()];
    let (res, provider_used, elapsed_ms) =
        translate::translate_texts(&sample, "en", "zh-CN", &settings).await?;
    Ok(TranslateTestOutput {
        translated: res.into_iter().next().unwrap_or_default(),
        provider_used,
        elapsed_ms,
    })
}

#[tauri::command]
fn save_secret(key_name: String, plaintext: String) -> Result<(), String> {
    system::dpapi::set_secret(&key_name, &plaintext)
}

#[tauri::command]
fn list_secrets() -> Vec<String> {
    system::dpapi::list_configured_secrets()
}

#[tauri::command]
async fn detect_wechat_ocr(state: State<'_, AppState>) -> Result<WeChatOcrStatus, String> {
    let ocr = state.ocr.clone();
    tokio::task::spawn_blocking(move || ocr.detect_wechat())
        .await
        .map_err(|e| format!("WeChat OCR detection panicked: {e}"))
}

#[tauri::command]
fn list_ocr_models(state: State<AppState>) -> Vec<OcrModelInfo> {
    model_mgr::list_models(&state.resource_dir)
}

#[tauri::command]
async fn download_ocr_model(
    app: AppHandle,
    model_id: String,
    mirror: Option<String>,
) -> Result<String, String> {
    model_mgr::download_model(&app, &model_id, mirror.as_deref().unwrap_or("hf-mirror")).await
}

#[tauri::command]
fn delete_ocr_model(model_id: String) -> Result<(), String> {
    model_mgr::delete_model(&model_id)
}

#[tauri::command]
fn get_settings(state: State<AppState>) -> AppSettings {
    state.settings.read().clone()
}

#[tauri::command]
fn get_shortcut_errors(state: State<AppState>) -> HashMap<String, String> {
    state.shortcut_errors.read().clone()
}

#[tauri::command]
async fn update_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: AppSettings,
) -> Result<HashMap<String, String>, String> {
    let (shortcuts_changed, autostart_changed) = {
        let prev = state.settings.read();
        (
            prev.shortcuts != settings.shortcuts,
            prev.autostart != settings.autostart,
        )
    };

    settings.save()?;

    if shortcuts_changed {
        system::register_shortcuts(&app, &settings.shortcuts);
    }

    if autostart_changed {
        let autostart_mgr = app.autolaunch();
        if settings.autostart {
            let _ = autostart_mgr.enable();
        } else {
            let _ = autostart_mgr.disable();
        }
    }

    *state.settings.write() = settings.clone();
    if let Some(cached) = state.latest_update.read().clone() {
        system::notify_tray_update(&app, &cached);
    }
    let _ = app.emit("settings:updated", &settings);
    Ok(state.shortcut_errors.read().clone())
}

#[tauri::command]
async fn open_settings(app: AppHandle) {
    window_mgr::open_settings_window(&app);
}

#[tauri::command]
fn get_app_version() -> String {
    updater::current_app_version()
}

#[tauri::command]
fn get_cached_update(state: State<AppState>) -> Option<updater::UpdateCheckResult> {
    state.latest_update.read().clone()
}

#[tauri::command]
async fn check_for_update(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<updater::UpdateCheckResult, String> {
    let result = updater::check_for_update().await?;
    *state.latest_update.write() = Some(result.clone());
    system::notify_tray_update(&app, &result);
    let _ = app.emit("update:checked", &result);
    Ok(result)
}

#[tauri::command]
async fn download_and_install_update(
    app: AppHandle,
    download_url: String,
    asset_name: String,
    expected_size: Option<u64>,
) -> Result<(), String> {
    updater::download_and_install(&app, download_url, asset_name, expected_size).await
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    updater::open_external_url(&url)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .plugin(tauri_plugin_dialog::init())
        .register_uri_scheme_protocol("pintrans", |ctx, request| {
            let path = request.uri().path();
            let state = ctx.app_handle().state::<AppState>();

            if let Some(rest) = path.strip_prefix("/capture/") {
                let req_id = rest.strip_suffix(".bmp").unwrap_or(rest);
                let guard = state.capture.read();
                if let Some(session) = guard.as_ref() {
                    if req_id.is_empty() || session.meta.session_id == req_id {
                        return HttpResponse::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "image/bmp")
                            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                            .header(header::CACHE_CONTROL, "private, max-age=3600")
                            .body(session.bmp_bytes.clone())
                            .unwrap();
                    }
                }
            } else if let Some(rest) = path.strip_prefix("/pin/") {
                let mut parts = rest.split('/');
                if let (Some(pin_id), Some(variant_raw)) = (parts.next(), parts.next()) {
                    let variant = variant_raw.strip_suffix(".png").unwrap_or(variant_raw);
                    let pins = state.pins.read();
                    if let Some(pin) = pins.get(pin_id) {
                        let bytes = if variant == "translated" {
                            pin.translated_png
                                .as_ref()
                                .unwrap_or(&pin.original_png)
                                .clone()
                        } else {
                            pin.original_png.clone()
                        };
                        return HttpResponse::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "image/png")
                            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                            .header(header::CACHE_CONTROL, "private, max-age=3600")
                            .body(bytes)
                            .unwrap();
                    }
                }
            }

            HttpResponse::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                .body(Vec::new())
                .unwrap()
        })
        .setup(move |app| {
            let resource_dir = app
                .path()
                .resource_dir()
                .unwrap_or_else(|_| PathBuf::from("."));
            let app_state = AppState::new(resource_dir);
            let initial_shortcuts = app_state.settings.read().shortcuts.clone();
            let auto_check_update = app_state.settings.read().auto_check_update;
            app.manage(app_state);

            let handle = app.handle();
            system::setup_tray(handle)?;
            system::register_shortcuts(handle, &initial_shortcuts);
            window_mgr::prewarm_windows(handle);

            if auto_check_update {
                let bg_handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    if let Ok(result) = updater::check_for_update().await {
                        let st = bg_handle.state::<AppState>();
                        *st.latest_update.write() = Some(result.clone());
                        system::notify_tray_update(&bg_handle, &result);
                        let _ = bg_handle.emit("update:checked", &result);
                    }
                });
            }

            if let Some(settings_win) = app.get_webview_window("settings") {
                let win_clone = settings_win.clone();
                settings_win.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = win_clone.hide();
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            trigger_capture,
            dismiss_capture,
            capture_frame_ready,
            pin_standby_ready,
            pin_frame_ready,
            show_pin_context_menu,
            get_capture_session,
            get_capture_image,
            create_pin,
            create_pin_from_capture,
            copy_capture_region,
            save_capture_region,
            get_pin_meta,
            get_pin_image,
            update_pin_translated_image,
            close_pin,
            copy_image_clipboard,
            copy_image_clipboard_raw,
            copy_text_clipboard,
            save_image_file,
            run_ocr,
            run_pin_ocr,
            run_inplace_translate,
            run_pin_translate,
            test_translate_connection,
            save_secret,
            list_secrets,
            detect_wechat_ocr,
            list_ocr_models,
            download_ocr_model,
            delete_ocr_model,
            get_settings,
            get_shortcut_errors,
            update_settings,
            open_settings,
            get_app_version,
            get_cached_update,
            check_for_update,
            download_and_install_update,
            open_external_url,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PinTrans");
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};
    use tauri_plugin_global_shortcut::Shortcut;

    #[test]
    fn test_win32_virtual_screen_capture_and_window_detection() {
        let session = capture::capture_virtual_screen("normal".to_string(), None)
            .expect("Win32 virtual screen capture should succeed");
        assert!(session.meta.width > 0 && session.meta.height > 0);
        assert!(!session.meta.monitors.is_empty());
        assert!(session.meta.primary_scale >= 1.0);
        assert!(session.meta.cursor_x >= 0 && session.meta.cursor_x < session.meta.width as i32);
        assert!(session.meta.cursor_y >= 0 && session.meta.cursor_y < session.meta.height as i32);
        assert!(
            !session.meta.windows.is_empty(),
            "Smart window detection should find at least one visible window"
        );
        // Verify skip_hwnd filters only the specified HWND
        let first_hwnd = session.meta.windows[0].hwnd;
        let filtered = capture::capture_virtual_screen("normal".to_string(), Some(first_hwnd))
            .expect("Filtered capture should succeed");
        assert!(
            filtered.meta.windows.iter().all(|w| w.hwnd != first_hwnd),
            "skip_hwnd should exclude only the capture overlay HWND"
        );
        assert_eq!(&session.bmp_bytes[..2], b"BM");
        assert_eq!(
            session.bmp_bytes.len(),
            capture::BMP_HEADER_SIZE
                + capture::bmp24_stride(session.meta.width) * (session.meta.height as usize)
        );
        let png_bytes = session.encode_png().expect("BMP24->PNG encode must succeed");
        assert_eq!(&png_bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        let decoded = image::load_from_memory(&png_bytes).expect("PNG must decode");
        assert_eq!(decoded.width(), session.meta.width);
        assert_eq!(decoded.height(), session.meta.height);

        // Verify sub-region fast crop
        let cropped = session
            .crop_region_png(10, 10, 64, 48)
            .expect("Sub-region crop should succeed");
        let crop_dec = image::load_from_memory(&cropped).expect("Cropped PNG must decode");
        assert_eq!(crop_dec.width(), 64);
        assert_eq!(crop_dec.height(), 48);
    }

    #[test]
    fn test_default_shortcuts_parse_cleanly() {
        let cfg = state::ShortcutConfig::default();
        for raw in [&cfg.capture, &cfg.capture_translate, &cfg.capture_ocr] {
            let norm = system::normalize_shortcut(raw);
            assert!(
                norm.parse::<Shortcut>().is_ok(),
                "Default shortcut '{raw}' normalized to '{norm}' failed to parse"
            );
        }
    }

    #[test]
    fn test_dpapi_encrypt_and_decrypt_roundtrip() {
        let secret = "sk-pintrans-dpapi-secret-测试-2026";
        let cipher = system::dpapi::protect_bytes(secret.as_bytes()).expect("DPAPI protect");
        assert_ne!(cipher, secret.as_bytes(), "Ciphertext must not equal plaintext");
        let plain = system::dpapi::unprotect_bytes(&cipher).expect("DPAPI unprotect");
        assert_eq!(String::from_utf8(plain).unwrap(), secret);
        println!(
            "[TEST OK] Windows DPAPI encryption/decryption verified ({} bytes)",
            cipher.len()
        );
    }

    #[test]
    fn test_auto_lang_routing_and_free_batch_translate() {
        assert_eq!(translate::resolve_target_lang("en", "auto"), "zh-CN");
        assert_eq!(translate::resolve_target_lang("ja", "auto"), "zh-CN");
        assert_eq!(translate::resolve_target_lang("zh", "auto"), "en");
        assert_eq!(translate::resolve_target_lang("en", "ja"), "ja");

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let samples = vec![
            "Zero-latency screen capture".to_string(),
            "Privacy first desktop translator".to_string(),
        ];
        let (out, provider, ms) = rt
            .block_on(translate::translate_texts(
                &samples,
                "en",
                "zh-CN",
                &AppSettings::default(),
            ))
            .expect("Built-in free translation channel should succeed");
        assert_eq!(out.len(), 2);
        assert!(!out[0].is_empty() && !out[1].is_empty());
        println!(
            "[TEST OK] {} batch translated 2 paragraphs in {}ms -> {:?}",
            provider, ms, out
        );
    }

    #[test]
    fn test_offline_paddle_ocr_on_real_screen_capture() {
        let session = capture::capture_virtual_screen("ocr".to_string(), None)
            .expect("Capture screen for OCR test");
        let png_bytes = session.encode_png().expect("Encode PNG for OCR test");
        let ocr = ocr::OcrService::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        let res = ocr
            .recognize(&png_bytes, "paddle", "ch")
            .expect("Offline PaddleOCR should succeed");
        assert!(res.image_width > 0 && res.image_height > 0);
        println!(
            "[TEST OK] Offline PaddleOCR finished in {}ms -> lang={}, lines={}, paragraphs={}",
            res.elapsed_ms,
            res.detected_lang,
            res.raw_lines.len(),
            res.paragraphs.len()
        );
    }

    #[test]
    fn test_wechat_ocr_detection_and_model_list() {
        // Verify registry path cleaning and numeric version sorting
        assert_eq!(
            ocr::wechat::normalize_install_root(r#""D:\软件\Weixin""#),
            Some(PathBuf::from(r"D:\软件\Weixin"))
        );
        assert_eq!(
            ocr::wechat::normalize_install_root(r#""D:\软件\Weixin\Weixin.exe",0"#),
            Some(PathBuf::from(r"D:\软件\Weixin"))
        );
        assert_eq!(
            ocr::wechat::compare_version_paths(
                std::path::Path::new("4.10.0.1"),
                std::path::Path::new("4.2.0.53")
            ),
            std::cmp::Ordering::Greater
        );

        // Verify WeChat 4.x directory scan when mmmojo_64.dll is in version dir without co-located wxocr.dll
        let tmp_root = std::env::temp_dir().join(format!("pintrans_wx_test_{}", uuid::Uuid::new_v4()));
        let ver_old = tmp_root.join("4.1.0.10");
        let ver_new = tmp_root.join("4.2.0.53");
        std::fs::create_dir_all(&ver_old).unwrap();
        std::fs::create_dir_all(&ver_new).unwrap();
        std::fs::write(ver_old.join("mmmojo_64.dll"), b"old").unwrap();
        std::fs::write(ver_new.join("mmmojo_64.dll"), b"new").unwrap();
        let scanned = ocr::wechat::scan_wechat_v4_dir(&tmp_root).expect("should find newest 4.x dir");
        assert_eq!(scanned.0, "4.2.0.53");
        assert_eq!(scanned.1, ver_new.join("mmmojo_64.dll"));
        assert!(scanned.2.is_none());
        let _ = std::fs::remove_dir_all(&tmp_root);

        let ocr = ocr::OcrService::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        let wc = ocr.detect_wechat();
        println!(
            "[TEST OK] WeChat OCR detection -> detected={}, version={:?}, ocr_path={:?}, mmmojo_path={:?}",
            wc.detected, wc.version, wc.ocr_path, wc.mmmojo_path
        );
        let models = model_mgr::list_models(&PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        assert_eq!(models.len(), 3);
        assert!(models[0].installed);
    }

    #[test]
    fn test_clipboard_text_and_image_roundtrip() {
        let sample_text = "PinTrans 原位翻译 Clipboard Test ✓";
        system::copy_text_to_clipboard(sample_text).expect("copy_text_to_clipboard failed");
        let mut cb = arboard::Clipboard::new().expect("open clipboard");
        assert_eq!(cb.get_text().expect("read clipboard text"), sample_text);

        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(16, 12, Rgba([0, 103, 192, 255]));
        let mut png_bytes = Vec::new();
        img.write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .expect("encode test png");

        system::copy_png_to_clipboard(&png_bytes).expect("copy_png_to_clipboard failed");
        let got = cb.get_image().expect("read clipboard image");
        assert_eq!(got.width, 16);
        assert_eq!(got.height, 12);

        // Verify repeated multi-threaded clipboard writes never fail with ERROR_CLIPBOARD_NOT_OPEN (1418)
        for i in 0..5 {
            let bytes = png_bytes.clone();
            std::thread::spawn(move || {
                system::copy_png_to_clipboard(&bytes)
                    .unwrap_or_else(|e| panic!("worker thread clipboard copy #{i} failed: {e}"));
            })
            .join()
            .expect("worker thread panicked");
        }
        let got2 = cb.get_image().expect("read clipboard image after worker threads");
        assert_eq!(got2.width, 16);
        assert_eq!(got2.height, 12);
    }
}
