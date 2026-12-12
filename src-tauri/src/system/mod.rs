pub mod dpapi;

use crate::state::{AppState, ShortcutConfig};
use crate::window_mgr;
use arboard::{Clipboard, ImageData};
use std::borrow::Cow;
use std::collections::HashMap;
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

pub fn setup_tray(app: &AppHandle) -> Result<(), String> {
    let item_capture = MenuItem::with_id(app, "tray_capture", "区域截图 (F1)", true, None::<&str>)
        .map_err(|e| e.to_string())?;
    let item_translate = MenuItem::with_id(
        app,
        "tray_translate",
        "截图并翻译 (Alt+F1)",
        true,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let item_ocr = MenuItem::with_id(
        app,
        "tray_ocr",
        "截图并 OCR (Ctrl+Shift+O)",
        true,
        None::<&str>,
    )
    .map_err(|e| e.to_string())?;
    let sep = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
    let item_settings =
        MenuItem::with_id(app, "tray_settings", "设置中心...", true, None::<&str>)
            .map_err(|e| e.to_string())?;
    let item_quit = MenuItem::with_id(app, "tray_quit", "退出 PinTrans", true, None::<&str>)
        .map_err(|e| e.to_string())?;

    let menu = Menu::with_items(
        app,
        &[
            &item_capture,
            &item_translate,
            &item_ocr,
            &sep,
            &item_settings,
            &item_quit,
        ],
    )
    .map_err(|e| e.to_string())?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .tooltip("PinTrans · F1 截图")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "tray_capture" => {
                window_mgr::spawn_trigger_capture(app.clone(), "normal".to_string());
            }
            "tray_translate" => {
                window_mgr::spawn_trigger_capture(app.clone(), "translate".to_string());
            }
            "tray_ocr" => {
                window_mgr::spawn_trigger_capture(app.clone(), "ocr".to_string());
            }
            "tray_settings" => {
                window_mgr::open_settings_window(app);
            }
            "tray_quit" => {
                window_mgr::quit_cleanly(app);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                window_mgr::open_settings_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn normalize_shortcut(raw: &str) -> String {
    raw.trim()
        .replace("Ctrl", "CommandOrControl")
        .replace(' ', "")
}

pub fn register_shortcuts(app: &AppHandle, config: &ShortcutConfig) {
    let manager = app.global_shortcut();
    let _ = manager.unregister_all();

    let mut errors = HashMap::new();
    let pairs = [
        ("capture", &config.capture, "normal"),
        ("captureTranslate", &config.capture_translate, "translate"),
        ("captureOcr", &config.capture_ocr, "ocr"),
    ];

    for (field, raw, mode) in pairs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = normalize_shortcut(trimmed);
        match normalized.parse::<Shortcut>() {
            Ok(shortcut) => {
                let mode_str = mode.to_string();
                if let Err(err) = manager.on_shortcut(shortcut, move |app_handle, _sc, event| {
                    if event.state == ShortcutState::Pressed {
                        window_mgr::spawn_trigger_capture(app_handle.clone(), mode_str.clone());
                    }
                }) {
                    eprintln!("[PinTrans] Failed to register shortcut '{trimmed}': {err}");
                    errors.insert(field.to_string(), format!("注册失败（可能被其他软件占用）: {err}"));
                }
            }
            Err(err) => {
                eprintln!("[PinTrans] Invalid shortcut '{trimmed}' ({normalized}): {err}");
                errors.insert(field.to_string(), format!("无效快捷键格式: {trimmed}"));
            }
        }
    }

    let state = app.state::<AppState>();
    *state.shortcut_errors.write() = errors;
}

pub fn copy_png_to_clipboard(png_bytes: &[u8]) -> Result<(), String> {
    let img = image::load_from_memory(png_bytes)
        .map_err(|e| format!("Decode PNG failed: {e}"))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    let mut clipboard = Clipboard::new().map_err(|e| format!("Clipboard init failed: {e}"))?;
    clipboard
        .set_image(ImageData {
            width: w as usize,
            height: h as usize,
            bytes: Cow::Owned(img.into_raw()),
        })
        .map_err(|e| format!("Clipboard set_image failed: {e}"))
}

pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    let mut clipboard = Clipboard::new().map_err(|e| format!("Clipboard init failed: {e}"))?;
    clipboard
        .set_text(text.to_string())
        .map_err(|e| format!("Clipboard set_text failed: {e}"))
}

pub fn save_png_to_file(path: &str, png_bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, png_bytes).map_err(|e| format!("Save file failed: {e}"))
}
