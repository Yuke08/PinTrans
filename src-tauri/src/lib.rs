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
async fn capture_overlay_mounted(app: AppHandle) {
    window_mgr::on_capture_overlay_mounted(&app).await;
}

#[tauri::command]
async fn capture_prewarm_done(app: AppHandle) {
    window_mgr::finish_capture_prewarm(&app).await;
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
    Ok(Response::new(session.build_bmp32_bytes()))
}

/// Fast path: crops directly from the in-memory capture buffer and creates a pin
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
            session.crop_region_bgra32(x, y, width, height)?,
        )
    };

    let (bgra, cw, ch) = crop_result;
    let png_bytes = tokio::task::spawn_blocking(move || {
        let rgb = system::bgra32_to_rgb24(&bgra, cw, ch);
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

/// Fast path: crops directly from the in-memory capture buffer and copies CF_DIB + PNG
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
    let (bgra, cw, ch) = {
        let guard = state.capture.read();
        let session = guard
            .as_ref()
            .ok_or_else(|| "No active capture session".to_string())?;
        session.crop_region_bgra32(x, y, width, height)?
    };

    tokio::task::spawn_blocking(move || system::copy_bgra32_region_to_clipboard(&bgra, cw, ch))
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
    let (bgra, cw, ch) = {
        let guard = state.capture.read();
        let session = guard
            .as_ref()
            .ok_or_else(|| "No active capture session".to_string())?;
        session.crop_region_bgra32(x, y, width, height)?
    };

    tokio::task::spawn_blocking(move || {
        let rgb = system::bgra32_to_rgb24(&bgra, cw, ch);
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
async fn pick_save_image_path(
    app: AppHandle,
    state: State<'_, AppState>,
    default_filename: String,
    anchor_x: Option<i32>,
    anchor_y: Option<i32>,
) -> Result<Option<String>, String> {
    let last_dir = state.settings.read().last_save_dir.clone();
    let default_dir = system::resolve_default_save_dir(&app, last_dir.as_deref());
    let anchor = match (anchor_x, anchor_y) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    let picked = system::pick_save_png_path(&app, default_dir, default_filename, anchor).await?;
    if let Some(ref chosen) = picked {
        if let Some(parent) = std::path::Path::new(chosen).parent() {
            let parent_str = parent.to_string_lossy().to_string();
            let mut settings = state.settings.write();
            if settings.last_save_dir.as_deref() != Some(parent_str.as_str()) {
                settings.last_save_dir = Some(parent_str);
                let _ = settings.save();
            }
        }
    }
    Ok(picked)
}

#[tauri::command]
async fn save_image_file(
    state: State<'_, AppState>,
    path: String,
    png_base64: String,
) -> Result<(), String> {
    let png_bytes = decode_b64_bytes(&png_base64)?;
    let path_for_dir = path.clone();
    tokio::task::spawn_blocking(move || system::save_png_to_file(&path, &png_bytes))
        .await
        .map_err(|e| format!("Save task panicked: {e}"))??;
    if let Some(parent) = std::path::Path::new(&path_for_dir).parent() {
        let parent_str = parent.to_string_lossy().to_string();
        let mut settings = state.settings.write();
        if settings.last_save_dir.as_deref() != Some(parent_str.as_str()) {
            settings.last_save_dir = Some(parent_str);
            let _ = settings.save();
        }
    }
    Ok(())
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
async fn download_wechat_ocr_runtime(
    app: AppHandle,
    state: State<'_, AppState>,
    mirror: Option<String>,
) -> Result<WeChatOcrStatus, String> {
    ocr::wechat::download_standalone_runtime(
        &app,
        mirror.as_deref().unwrap_or("mirror"),
        Some(&state.resource_dir),
    )
    .await
}

#[tauri::command]
async fn delete_wechat_ocr_runtime(state: State<'_, AppState>) -> Result<WeChatOcrStatus, String> {
    let rd = state.resource_dir.clone();
    tokio::task::spawn_blocking(move || ocr::wechat::delete_standalone_runtime(Some(&rd)))
        .await
        .map_err(|e| format!("Delete WeChatOCR runtime panicked: {e}"))?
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
    mut settings: AppSettings,
) -> Result<HashMap<String, String>, String> {
    let (shortcuts_changed, autostart_changed, prev_save_dir, prev_win_pos) = {
        let prev = state.settings.read();
        (
            prev.shortcuts != settings.shortcuts,
            prev.autostart != settings.autostart,
            prev.last_save_dir.clone(),
            prev.settings_window_pos,
        )
    };

    if settings.last_save_dir.is_none() {
        settings.last_save_dir = prev_save_dir;
    }
    if settings.settings_window_pos.is_none() {
        settings.settings_window_pos = prev_win_pos;
    }

    // Apply Windows HKCU Run autostart BEFORE persisting so failures surface immediately to the user
    if autostart_changed || (settings.autostart && !system::autostart::is_autostart_enabled()) {
        system::autostart::set_autostart(settings.autostart)?;
    }

    settings.save()?;

    if shortcuts_changed {
        system::register_shortcuts(&app, &settings.shortcuts);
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
                        let body = session.build_bmp32_bytes();
                        return HttpResponse::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "image/bmp")
                            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                            .header(header::CACHE_CONTROL, "private, max-age=3600")
                            .body(body)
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
            // Sync initial autostart setting with Windows HKCU Run registry so config & OS never drift
            {
                let mut st = app_state.settings.write();
                if st.autostart && !system::autostart::is_autostart_enabled() {
                    if let Err(err) = system::autostart::set_autostart(true) {
                        eprintln!("[PinTrans] Failed to sync autostart on launch: {err}");
                        st.autostart = false;
                        let _ = st.save();
                    }
                }
            }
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
                window_mgr::restore_settings_window_position(handle, &settings_win);

                let start_minimized = std::env::args().any(|a| a == "--minimized");
                if start_minimized {
                    let _ = settings_win.hide();
                }

                let win_clone = settings_win.clone();
                let app_ev = handle.clone();
                settings_win.on_window_event(move |event| match event {
                    WindowEvent::Moved(pos) => {
                        // Ignore Windows minimized sentinel positions (e.g. -32000, -32000)
                        if pos.x > -20000 && pos.y > -20000 {
                            let st = app_ev.state::<AppState>();
                            *st.settings_last_pos.write() = Some((pos.x, pos.y));
                        }
                    }
                    WindowEvent::Focused(false) => {
                        window_mgr::persist_settings_window_position(&app_ev);
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        window_mgr::persist_settings_window_position(&app_ev);
                        let _ = win_clone.hide();
                    }
                    _ => {}
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            trigger_capture,
            dismiss_capture,
            capture_frame_ready,
            capture_overlay_mounted,
            capture_prewarm_done,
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
            pick_save_image_path,
            save_image_file,
            run_ocr,
            run_pin_ocr,
            run_inplace_translate,
            run_pin_translate,
            test_translate_connection,
            save_secret,
            list_secrets,
            detect_wechat_ocr,
            download_wechat_ocr_runtime,
            delete_wechat_ocr_runtime,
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
        capture::prewarm_dxgi();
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
        let bmp_bytes = session.build_bmp32_bytes();
        assert_eq!(&bmp_bytes[..2], b"BM");
        assert_eq!(
            bmp_bytes.len(),
            capture::BMP_HEADER_SIZE
                + (session.meta.width as usize) * (session.meta.height as usize) * 4
        );
        let png_bytes = session.encode_png().expect("BGRA32->PNG encode must succeed");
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

    #[test]
    fn test_windows_hkcu_autostart_registry_roundtrip() {
        let test_name = format!("PinTrans_UnitTest_{}", uuid::Uuid::new_v4());
        let cmd = r#""C:\Program Files\PinTrans\pintrans.exe" --minimized"#;

        system::autostart::write_hkcu_run_value(&test_name, cmd)
            .expect("writing HKCU Run value must succeed");
        assert_eq!(
            system::autostart::read_hkcu_run_value(&test_name).as_deref(),
            Some(cmd),
            "HKCU Run value must match written command"
        );
        system::autostart::delete_hkcu_run_value(&test_name)
            .expect("deleting HKCU Run value must succeed");
        assert!(
            system::autostart::read_hkcu_run_value(&test_name).is_none(),
            "HKCU Run value must be removed after delete"
        );
    }

    #[test]
    fn test_paragraph_clustering_code_language_and_overlap_safety() {
        use layout::{cluster_lines_into_paragraphs, BBox, OcrLine};

        let mk_line = |id: &str, text: &str, x: f32, y: f32, w: f32, h: f32| OcrLine {
            id: id.to_string(),
            text: text.to_string(),
            confidence: 0.99,
            quad: [(x, y), (x + w, y), (x + w, y + h), (x, y + h)],
            bbox: BBox {
                x,
                y,
                width: w,
                height: h,
            },
        };

        let lines = vec![
            mk_line("l0", "人工智能正在改变我们的日常工作方式，从截图识别到翻译。", 10.0, 10.0, 560.0, 20.0),
            mk_line("l1", "本地离线引擎在保护隐私的同时提供高精度文字提取能力。", 10.0, 34.0, 540.0, 20.0),
            // Overlapping/close English section label should NOT merge into Chinese or wide body
            mk_line("l2", "English paragraph (OCR / EN→ZH)", 10.0, 62.0, 240.0, 20.0),
            mk_line("l3", "Artificial intelligence is transforming everyday software workflows.", 10.0, 88.0, 640.0, 20.0),
            // Code line should NEVER merge into prose
            mk_line("l4", "const total = items.reduce((a, b) => a + b, 0);", 10.0, 114.0, 520.0, 20.0),
        ];

        let paras = cluster_lines_into_paragraphs(&lines, None);
        assert_eq!(paras.len(), 4, "Expected 4 distinct blocks (ZH para, EN label, EN body, code): {paras:#?}");
        assert!(paras[0].text.contains("人工智能") && paras[0].text.contains("本地离线引擎"));
        assert_eq!(paras[1].text, "English paragraph (OCR / EN→ZH)");
        assert!(paras[2].text.contains("Artificial intelligence"));
        assert!(paras[3].text.starts_with("const total"));

        // Verify overlapping boxes are cleanly separated with no vertical overlap
        let overlapping = vec![
            mk_line("o0", "First block text here", 10.0, 10.0, 300.0, 28.0),
            mk_line("o1", "const x = 42;", 10.0, 28.0, 300.0, 28.0),
        ];
        let sep = cluster_lines_into_paragraphs(&overlapping, None);
        assert_eq!(sep.len(), 2);
        assert!(
            sep[0].bbox.y + sep[0].bbox.height <= sep[1].bbox.y + 0.01,
            "Adjacent blocks must not overlap vertically: {:?} vs {:?}",
            sep[0].bbox,
            sep[1].bbox
        );
    }

    #[tokio::test]
    async fn test_missing_api_key_returns_explicit_error() {
        // Test LLM without key (non-local URL)
        let mut llm_settings = AppSettings::default();
        llm_settings.translate_provider = "llm".to_string();
        llm_settings.llm_base_url = "https://api.deepseek.com/v1".to_string();
        let sample = vec!["Hello world".to_string()];
        if system::dpapi::get_secret("llm_api_key").is_none() {
            let err = translate::translate_texts(&sample, "en", "zh-CN", &llm_settings)
                .await
                .expect_err("LLM without API key must fail explicitly");
            assert!(err.contains("API Key"), "Unexpected error message: {err}");
        }

        // Test Classic DeepL without key
        let mut classic_settings = AppSettings::default();
        classic_settings.translate_provider = "classic".to_string();
        classic_settings.classic_provider = "deepl".to_string();
        if system::dpapi::get_secret("deepl_api_key").is_none() {
            let err = translate::translate_texts(&sample, "en", "zh-CN", &classic_settings)
                .await
                .expect_err("DeepL without API key must fail explicitly");
            assert!(err.contains("DeepL"), "Unexpected error message: {err}");
        }
    }

    #[tokio::test]
    async fn test_mixed_language_per_paragraph_auto_translation() {
        use layout::{BBox, OcrParagraph, OcrResult};

        let ocr = OcrResult {
            image_width: 900,
            image_height: 200,
            detected_lang: "zh".to_string(),
            engine_used: "PaddleOCR (ch_PP-OCRv4)".to_string(),
            fallback_notice: None,
            elapsed_ms: 50,
            raw_lines: vec![],
            paragraphs: vec![
                OcrParagraph {
                    id: "p-0".to_string(),
                    text: "人工智能正在改变软件开发方式。".to_string(),
                    line_ids: vec!["l0".to_string()],
                    bbox: BBox { x: 10.0, y: 10.0, width: 400.0, height: 24.0 },
                    avg_line_height: 24.0,
                    bg_color: [255, 255, 255],
                    fg_color: [18, 22, 28],
                    is_complex_bg: false,
                },
                OcrParagraph {
                    id: "p-1".to_string(),
                    text: "Artificial intelligence is transforming software workflows.".to_string(),
                    line_ids: vec!["l1".to_string()],
                    bbox: BBox { x: 10.0, y: 50.0, width: 500.0, height: 24.0 },
                    avg_line_height: 24.0,
                    bg_color: [255, 255, 255],
                    fg_color: [18, 22, 28],
                    is_complex_bg: false,
                },
                OcrParagraph {
                    id: "p-2".to_string(),
                    text: "const total = items.reduce((a, b) => a + b, 0);".to_string(),
                    line_ids: vec!["l2".to_string()],
                    bbox: BBox { x: 10.0, y: 90.0, width: 480.0, height: 24.0 },
                    avg_line_height: 24.0,
                    bg_color: [255, 255, 255],
                    fg_color: [18, 22, 28],
                    is_complex_bg: false,
                },
            ],
        };

        let res = translate::translate_ocr_result(ocr, "auto", &AppSettings::default())
            .await
            .expect("Mixed-language auto translation should succeed");
        assert_eq!(res.source_lang, "mixed");
        assert_eq!(res.blocks.len(), 3);
        // Chinese paragraph translated into English (ASCII letters)
        assert!(
            res.blocks[0].translated.chars().any(|c| c.is_ascii_alphabetic()),
            "Chinese paragraph should translate to English: {:?}",
            res.blocks[0].translated
        );
        // English paragraph translated into Chinese (Han chars)
        assert!(
            res.blocks[1]
                .translated
                .chars()
                .any(|c| (0x4E00..=0x9FFF).contains(&(c as u32))),
            "English paragraph should translate to Chinese: {:?}",
            res.blocks[1].translated
        );
        // Code line preserved verbatim
        assert_eq!(
            res.blocks[2].translated,
            "const total = items.reduce((a, b) => a + b, 0);"
        );
        println!(
            "[TEST OK] Mixed auto-translate in {}ms -> ZH->EN: {:?} | EN->ZH: {:?}",
            res.elapsed_ms, res.blocks[0].translated, res.blocks[1].translated
        );
    }

    #[test]
    fn test_wechat_ocr_selection_runs_or_degrades_cleanly() {
        let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(64, 32, Rgba([255, 255, 255, 255]));
        let mut png_bytes = Vec::new();
        img.write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();

        let ocr = ocr::OcrService::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        let status = ocr.detect_wechat();
        let res = ocr
            .recognize(&png_bytes, "wechat", "ch")
            .expect("OCR with wechat preference must succeed or degrade cleanly to PaddleOCR");

        if status.runnable {
            assert_eq!(res.engine_used, "WeChatOCR");
            assert!(
                res.fallback_notice.is_none(),
                "Runnable WeChatOCR should not report fallback notice: {:?}",
                res.fallback_notice
            );

            // End-to-end verification on a real desktop capture (cold + warm persistent worker)
            let session = capture::capture_virtual_screen("ocr".to_string(), None)
                .expect("Capture screen for WeChatOCR test");
            let screen_png = session.encode_png().expect("Encode screen PNG");
            let r1 = ocr
                .recognize(&screen_png, "wechat", "ch")
                .expect("WeChatOCR cold screen capture must succeed");
            assert_eq!(r1.engine_used, "WeChatOCR");
            assert!(r1.fallback_notice.is_none());
            let r2 = ocr
                .recognize(&screen_png, "wechat", "ch")
                .expect("WeChatOCR warm persistent capture must succeed");
            assert_eq!(r2.engine_used, "WeChatOCR");
            assert!(r2.fallback_notice.is_none());
            let sample: Vec<&str> = r2.raw_lines.iter().take(6).map(|l| l.text.as_str()).collect();
            println!(
                "[TEST OK] Live WeChatOCR -> call1={}ms, call2(warm)={}ms, lines={}, paras={}, sample={:?}",
                r1.elapsed_ms,
                r2.elapsed_ms,
                r2.raw_lines.len(),
                r2.paragraphs.len(),
                sample
            );
            ocr.shutdown();
        } else {
            let notice = res
                .fallback_notice
                .expect("Unavailable WeChatOCR fallback must provide an explicit notice");
            assert!(
                notice.contains("降级") && notice.contains("PaddleOCR"),
                "Fallback notice must clearly state degradation to PaddleOCR: {notice}"
            );
            assert!(res.engine_used.contains("PaddleOCR"));
        }
    }

    #[test]
    fn test_wechat_ocr_reading_order_sort_never_panics_on_staggered_boxes() {
        use layout::{BBox, OcrLine};

        let mut lines: Vec<OcrLine> = Vec::new();
        for k in 0..40 {
            for (x, dy) in [(200.0f32, 0.0f32), (100.0, 8.0), (50.0, 16.0)] {
                let y = (k * 30) as f32 + dy;
                lines.push(OcrLine {
                    id: String::new(),
                    text: format!("k{k}-{x}"),
                    confidence: 0.99,
                    quad: [(x, y), (x + 40.0, y), (x + 40.0, y + 20.0), (x, y + 20.0)],
                    bbox: BBox {
                        x,
                        y,
                        width: 40.0,
                        height: 20.0,
                    },
                });
            }
        }
        // Reversed staggered boxes previously triggered a driftsort panic on rustc >= 1.81
        lines.reverse();
        let sorted = ocr::wechat::sort_ocr_lines_reading_order(lines);
        assert_eq!(sorted.len(), 120);
        assert_eq!(sorted[0].id, "l-0");
        assert_eq!(sorted[119].id, "l-119");
        // Verify first two boxes in row 0 (y=0 and y=8, within tol=10) are ordered left-to-right (x=100 before x=200)
        assert!(sorted[0].bbox.x < sorted[1].bbox.x);
    }

    #[test]
    fn test_wechat_zip_extractor_rejects_corrupt_archive_and_oversized_cd() {
        let tmp_dir = std::env::temp_dir().join(format!("pintrans_zip_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        // 1. Corrupt non-ZIP payload
        let bad_zip = tmp_dir.join("bad.nupkg");
        std::fs::write(&bad_zip, b"not a zip file at all 1234567890").unwrap();
        assert!(ocr::wechat::extract_wco_data_from_zip(&bad_zip, &tmp_dir).is_err());

        // 2. Crafted EOCD claiming 512MB central directory on a 22-byte file must fail cleanly (no OOM)
        let oom_zip = tmp_dir.join("oom.nupkg");
        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(b"PK\x05\x06");
        eocd[12..16].copy_from_slice(&(512u32 * 1024 * 1024).to_le_bytes());
        eocd[16..20].copy_from_slice(&0u32.to_le_bytes());
        std::fs::write(&oom_zip, &eocd).unwrap();
        assert!(ocr::wechat::extract_wco_data_from_zip(&oom_zip, &tmp_dir).is_err());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
