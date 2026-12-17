pub mod dpapi;

use crate::state::{AppState, ShortcutConfig};
use crate::window_mgr;
#[cfg(not(windows))]
use arboard::{Clipboard, ImageData};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::ImageEncoder;
#[cfg(not(windows))]
use std::borrow::Cow;
use std::collections::HashMap;
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

#[cfg(windows)]
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND},
        Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB},
        System::{
            DataExchange::{
                CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
                SetClipboardData,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HMENU, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        },
    },
};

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
    let item_update =
        MenuItem::with_id(app, "tray_check_update", "检查更新...", true, None::<&str>)
            .map_err(|e| e.to_string())?;
    let item_quit = MenuItem::with_id(app, "tray_quit", "退出 PinTrans", true, None::<&str>)
        .map_err(|e| e.to_string())?;

    *app.state::<AppState>().tray_update_item.write() = Some(item_update.clone());

    let menu = Menu::with_items(
        app,
        &[
            &item_capture,
            &item_translate,
            &item_ocr,
            &sep,
            &item_settings,
            &item_update,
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
            "tray_check_update" => {
                window_mgr::open_settings_window(app);
                let _ = app.emit(
                    "settings:navigate",
                    serde_json::json!({ "pane": "about", "checkUpdate": true }),
                );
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

pub fn notify_tray_update(app: &AppHandle, result: &crate::updater::UpdateCheckResult) {
    let state = app.state::<AppState>();
    let en = state.settings.read().language == "en-US";
    let label = if result.has_update {
        if en {
            format!("Update Available (v{})...", result.latest_version)
        } else {
            format!("发现新版本 (v{})...", result.latest_version)
        }
    } else if en {
        "Check for Updates...".to_string()
    } else {
        "检查更新...".to_string()
    };

    if let Some(item) = state.tray_update_item.read().as_ref() {
        let _ = item.set_text(label);
    }

    if let Some(tray) = app.tray_by_id("main-tray") {
        let tooltip = if result.has_update {
            if en {
                format!("PinTrans · Update v{} available", result.latest_version)
            } else {
                format!("PinTrans · 发现新版本 v{}", result.latest_version)
            }
        } else {
            "PinTrans · F1 截图".to_string()
        };
        let _ = tray.set_tooltip(Some(tooltip));
    }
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

#[cfg(windows)]
mod win_clipboard {
    use super::*;
    use std::ptr;
    use std::time::Duration;

    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;

    /// Owns a thread-local message-only HWND + open Win32 clipboard handle.
    /// Using a real thread-owned HWND (never NULL) ensures EmptyClipboard() assigns
    /// clipboard ownership to our thread and prevents ERROR_CLIPBOARD_NOT_OPEN (1418).
    struct ClipboardGuard {
        hwnd: HWND,
    }

    impl ClipboardGuard {
        fn open() -> Result<Self, String> {
            unsafe {
                let class_name: [u16; 7] = [
                    b'S' as u16,
                    b'T' as u16,
                    b'A' as u16,
                    b'T' as u16,
                    b'I' as u16,
                    b'C' as u16,
                    0,
                ];
                let empty: [u16; 1] = [0];
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(empty.as_ptr()),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    HMENU::default(),
                    HINSTANCE::default(),
                    None,
                )
                .map_err(|e| format!("Failed to create clipboard owner window: {e}"))?;

                let mut last_err = String::new();
                for attempt in 0..30 {
                    match OpenClipboard(hwnd) {
                        Ok(()) => {
                            if let Err(e) = EmptyClipboard() {
                                let _ = CloseClipboard();
                                let _ = DestroyWindow(hwnd);
                                return Err(format!("EmptyClipboard failed: {e}"));
                            }
                            return Ok(Self { hwnd });
                        }
                        Err(e) => {
                            last_err = e.to_string();
                            if attempt + 1 < 30 {
                                std::thread::sleep(Duration::from_millis(10));
                            }
                        }
                    }
                }

                let _ = DestroyWindow(hwnd);
                Err(format!("OpenClipboard failed after retries: {last_err}"))
            }
        }

        fn set_bytes(&self, format: u32, data: &[u8]) -> Result<(), String> {
            unsafe {
                let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, data.len())
                    .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
                let locked = GlobalLock(hmem);
                if locked.is_null() {
                    let _ = GlobalFree(hmem);
                    return Err("GlobalLock returned null".to_string());
                }
                ptr::copy_nonoverlapping(data.as_ptr(), locked as *mut u8, data.len());
                let _ = GlobalUnlock(hmem);

                if let Err(e) = SetClipboardData(format, HANDLE(hmem.0)) {
                    let _ = GlobalFree(hmem);
                    return Err(format!("SetClipboardData(format={format}) failed: {e}"));
                }
                Ok(())
            }
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    fn png_clipboard_format() -> u32 {
        let name: [u16; 4] = [b'P' as u16, b'N' as u16, b'G' as u16, 0];
        unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) }
    }

    pub fn write_dib_and_png(dib_bytes: &[u8], png_bytes: Option<&[u8]>) -> Result<(), String> {
        let guard = ClipboardGuard::open()?;
        guard.set_bytes(CF_DIB, dib_bytes)?;
        if let Some(png) = png_bytes {
            let png_fmt = png_clipboard_format();
            if png_fmt != 0 {
                // Best-effort PNG format alongside CF_DIB for browsers/chat apps/editors
                let _ = guard.set_bytes(png_fmt, png);
            }
        }
        Ok(())
    }

    pub fn write_unicode_text(text: &str) -> Result<(), String> {
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        utf16.push(0);
        let byte_len = utf16.len() * 2;
        let bytes = unsafe { std::slice::from_raw_parts(utf16.as_ptr() as *const u8, byte_len) };
        let guard = ClipboardGuard::open()?;
        guard.set_bytes(CF_UNICODETEXT, bytes)
    }

    pub fn build_dib_from_rgba(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let pixel_bytes = (width as usize) * (height as usize) * 4;
        let mut out = vec![0u8; header_size + pixel_bytes];

        let header = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: width as i32,
            biHeight: height as i32, // standard bottom-up DIB for maximum Windows app compatibility
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: pixel_bytes as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        unsafe {
            ptr::copy_nonoverlapping(
                &header as *const BITMAPINFOHEADER as *const u8,
                out.as_mut_ptr(),
                header_size,
            );
        }

        let row_bytes = (width as usize) * 4;
        for y in 0..(height as usize) {
            let src_row = &rgba[y * row_bytes..(y + 1) * row_bytes];
            let dst_y = (height as usize) - 1 - y;
            let dst_row = &mut out[header_size + dst_y * row_bytes..header_size + (dst_y + 1) * row_bytes];
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                d[0] = s[2]; // B
                d[1] = s[1]; // G
                d[2] = s[0]; // R
                d[3] = s[3]; // A
            }
        }
        out
    }

    pub fn build_dib_from_bgr24_topdown(
        bgr24: &[u8],
        width: u32,
        height: u32,
        src_stride: usize,
    ) -> Vec<u8> {
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let pixel_bytes = (width as usize) * (height as usize) * 4;
        let mut out = vec![0u8; header_size + pixel_bytes];

        let header = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: width as i32,
            biHeight: height as i32, // bottom-up 32-bit BGRA DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: pixel_bytes as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        unsafe {
            ptr::copy_nonoverlapping(
                &header as *const BITMAPINFOHEADER as *const u8,
                out.as_mut_ptr(),
                header_size,
            );
        }

        let dst_row_bytes = (width as usize) * 4;
        for y in 0..(height as usize) {
            let src_row = &bgr24[y * src_stride..y * src_stride + (width as usize) * 3];
            let dst_y = (height as usize) - 1 - y;
            let dst_row = &mut out
                [header_size + dst_y * dst_row_bytes..header_size + (dst_y + 1) * dst_row_bytes];
            for (s, d) in src_row.chunks_exact(3).zip(dst_row.chunks_exact_mut(4)) {
                d[0] = s[0]; // B
                d[1] = s[1]; // G
                d[2] = s[2]; // R
                d[3] = 255;  // Opaque alpha
            }
        }
        out
    }
}

pub fn encode_rgb24_to_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut png_bytes = Vec::with_capacity(((width * height) as usize).max(4096) / 2);
    let encoder =
        PngEncoder::new_with_quality(&mut png_bytes, CompressionType::Fast, FilterType::Sub);
    encoder
        .write_image(rgb, width, height, image::ExtendedColorType::Rgb8)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(png_bytes)
}

pub fn copy_bgr24_region_to_clipboard(
    bgr24: &[u8],
    width: u32,
    height: u32,
    row_stride: usize,
) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("Empty image region".to_string());
    }

    // Build RGB24 for fast PNG encoding (so browsers/chat apps get lossless PNG too)
    let mut rgb = vec![0u8; (width as usize) * (height as usize) * 3];
    for y in 0..(height as usize) {
        let src_row = &bgr24[y * row_stride..y * row_stride + (width as usize) * 3];
        let dst_row = &mut rgb[y * (width as usize) * 3..(y + 1) * (width as usize) * 3];
        for (s, d) in src_row.chunks_exact(3).zip(dst_row.chunks_exact_mut(3)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
        }
    }
    let png_bytes = encode_rgb24_to_png(&rgb, width, height).ok();

    #[cfg(windows)]
    {
        let dib = win_clipboard::build_dib_from_bgr24_topdown(bgr24, width, height, row_stride);
        win_clipboard::write_dib_and_png(&dib, png_bytes.as_deref())
    }
    #[cfg(not(windows))]
    {
        let png = png_bytes.ok_or_else(|| "PNG encode failed".to_string())?;
        copy_png_to_clipboard(&png)
    }
}

pub fn copy_png_to_clipboard(png_bytes: &[u8]) -> Result<(), String> {
    let img = image::load_from_memory(png_bytes)
        .map_err(|e| format!("Decode PNG failed: {e}"))?
        .to_rgba8();
    let (w, h) = img.dimensions();

    #[cfg(windows)]
    {
        let dib = win_clipboard::build_dib_from_rgba(img.as_raw(), w, h);
        win_clipboard::write_dib_and_png(&dib, Some(png_bytes))
    }
    #[cfg(not(windows))]
    {
        let mut clipboard = Clipboard::new().map_err(|e| format!("Clipboard init failed: {e}"))?;
        clipboard
            .set_image(ImageData {
                width: w as usize,
                height: h as usize,
                bytes: Cow::Owned(img.into_raw()),
            })
            .map_err(|e| format!("Clipboard set_image failed: {e}"))
    }
}

pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_clipboard::write_unicode_text(text)
    }
    #[cfg(not(windows))]
    {
        let mut clipboard = Clipboard::new().map_err(|e| format!("Clipboard init failed: {e}"))?;
        clipboard
            .set_text(text.to_string())
            .map_err(|e| format!("Clipboard set_text failed: {e}"))
    }
}

pub fn save_png_to_file(path: &str, png_bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, png_bytes).map_err(|e| format!("Save file failed: {e}"))
}

/// Resolves a safe default directory for Save As dialogs (never falls back to C:\Windows\System32).
pub fn resolve_default_save_dir(app: &AppHandle, last_save_dir: Option<&str>) -> std::path::PathBuf {
    let is_safe_dir = |p: &std::path::Path| -> bool {
        if !p.is_dir() {
            return false;
        }
        let lower = p.to_string_lossy().to_ascii_lowercase();
        !lower.contains("\\windows\\system32") && !lower.contains("\\windows\\syswow64")
    };

    if let Some(last) = last_save_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let p = std::path::PathBuf::from(last);
        if is_safe_dir(&p) {
            return p;
        }
    }

    if let Ok(pics) = app.path().picture_dir() {
        if is_safe_dir(&pics) {
            return pics;
        }
    }

    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let base = std::path::PathBuf::from(profile);
        for sub in ["Pictures", "Desktop"] {
            let candidate = base.join(sub);
            if is_safe_dir(&candidate) {
                return candidate;
            }
        }
        if is_safe_dir(&base) {
            return base;
        }
    }

    if let Ok(desktop) = app.path().desktop_dir() {
        if is_safe_dir(&desktop) {
            return desktop;
        }
    }

    std::env::temp_dir()
}

/// Opens a native PNG Save File dialog anchored to the monitor containing `anchor_pos` (physical screen coords)
/// so multi-monitor workflows on secondary displays never jump back to the primary monitor.
pub async fn pick_save_png_path(
    app: &AppHandle,
    default_dir: std::path::PathBuf,
    file_name: String,
    anchor_pos: Option<(i32, i32)>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;

    #[cfg(windows)]
    {
        let app_clone = app.clone();
        let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();

        // Create a tiny hidden top-level owner HWND at (ax, ay) so Windows IFileSaveDialog
        // centers itself on the active monitor instead of the primary monitor.
        let owner_raw: Option<isize> = if let Some((ax, ay)) = anchor_pos {
            let (htx, hrx) = tokio::sync::oneshot::channel::<Option<isize>>();
            let _ = app.run_on_main_thread(move || {
                let raw = unsafe {
                    let class_name: [u16; 7] = [
                        b'S' as u16,
                        b'T' as u16,
                        b'A' as u16,
                        b'T' as u16,
                        b'I' as u16,
                        b'C' as u16,
                        0,
                    ];
                    let empty: [u16; 1] = [0];
                    // WS_POPUP = 0x80000000, WS_EX_TOOLWINDOW = 0x00000080 (invisible, no taskbar)
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0x0000_0080),
                        PCWSTR(class_name.as_ptr()),
                        PCWSTR(empty.as_ptr()),
                        WINDOW_STYLE(0x8000_0000),
                        ax,
                        ay,
                        1,
                        1,
                        HWND::default(),
                        HMENU::default(),
                        HINSTANCE::default(),
                        None,
                    )
                    .ok()
                    .map(|h| h.0 as isize)
                };
                let _ = htx.send(raw);
            });
            hrx.await.ok().flatten()
        } else {
            None
        };

        struct AnchorWindowHandle(isize);
        impl raw_window_handle::HasWindowHandle for AnchorWindowHandle {
            fn window_handle(
                &self,
            ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
                let nz = std::num::NonZeroIsize::new(self.0)
                    .ok_or(raw_window_handle::HandleError::Unavailable)?;
                let raw = raw_window_handle::RawWindowHandle::Win32(
                    raw_window_handle::Win32WindowHandle::new(nz),
                );
                Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
            }
        }
        impl raw_window_handle::HasDisplayHandle for AnchorWindowHandle {
            fn display_handle(
                &self,
            ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
                let raw = raw_window_handle::RawDisplayHandle::Windows(
                    raw_window_handle::WindowsDisplayHandle::new(),
                );
                Ok(unsafe { raw_window_handle::DisplayHandle::borrow_raw(raw) })
            }
        }

        let mut builder = app_clone
            .dialog()
            .file()
            .set_directory(default_dir)
            .set_file_name(&file_name)
            .add_filter("PNG Image", &["png"]);

        if let Some(hwnd_val) = owner_raw {
            let anchor = AnchorWindowHandle(hwnd_val);
            builder = builder.set_parent(&anchor);
        }

        let app_cleanup = app.clone();
        builder.save_file(move |picked| {
            if let Some(hwnd_val) = owner_raw {
                let _ = app_cleanup.run_on_main_thread(move || unsafe {
                    let _ = DestroyWindow(HWND(hwnd_val as *mut _));
                });
            }
            let out = picked.and_then(|fp| fp.into_path().ok().map(|p| p.to_string_lossy().to_string()));
            let _ = tx.send(out);
        });

        rx.await.map_err(|e| format!("Save dialog cancelled unexpectedly: {e}"))
    }

    #[cfg(not(windows))]
    {
        let _ = anchor_pos;
        let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
        app.dialog()
            .file()
            .set_directory(default_dir)
            .set_file_name(&file_name)
            .add_filter("PNG Image", &["png"])
            .save_file(move |picked| {
                let out =
                    picked.and_then(|fp| fp.into_path().ok().map(|p| p.to_string_lossy().to_string()));
                let _ = tx.send(out);
            });
        rx.await.map_err(|e| format!("Save dialog cancelled unexpectedly: {e}"))
    }
}

/// Direct, reliable Windows HKCU Run autostart manager.
/// Targets HKCU\Software\Microsoft\Windows\CurrentVersion\Run so current-user installs
/// never fail silently trying HKLM or ignoring errors.
pub mod autostart {
    pub const APP_VALUE_NAME: &str = "PinTrans";

    #[cfg(windows)]
    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    #[cfg(windows)]
    const STARTUP_APPROVED_SUBKEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

    #[cfg(windows)]
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR},
            System::Registry::{
                RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
                RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_BINARY,
                REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
            },
        },
    };

    #[cfg(windows)]
    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[cfg(windows)]
    pub fn write_hkcu_run_value(value_name: &str, command: &str) -> Result<(), String> {
        let subkey_w = to_wide(RUN_SUBKEY);
        let name_w = to_wide(value_name);
        let cmd_w = to_wide(command);
        let cmd_bytes = unsafe {
            std::slice::from_raw_parts(cmd_w.as_ptr() as *const u8, cmd_w.len() * 2)
        };

        unsafe {
            let mut hkey = HKEY::default();
            let err = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            );
            if err != WIN32_ERROR(0) {
                return Err(format!("无法打开开机自启注册表项 (Win32 error {})", err.0));
            }
            let set_err = RegSetValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                0,
                REG_SZ,
                Some(cmd_bytes),
            );
            let _ = RegCloseKey(hkey);
            if set_err != WIN32_ERROR(0) {
                return Err(format!("写入开机自启注册表项失败 (Win32 error {})", set_err.0));
            }

            // Ensure Windows Task Manager StartupApproved override is enabled if present
            let approved_w = to_wide(STARTUP_APPROVED_SUBKEY);
            let mut ahkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(approved_w.as_ptr()),
                0,
                KEY_WRITE,
                &mut ahkey,
            ) == WIN32_ERROR(0)
            {
                let enabled_val: [u8; 12] = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                let _ = RegSetValueExW(
                    ahkey,
                    PCWSTR(name_w.as_ptr()),
                    0,
                    REG_BINARY,
                    Some(&enabled_val),
                );
                let _ = RegCloseKey(ahkey);
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    pub fn read_hkcu_run_value(value_name: &str) -> Option<String> {
        let subkey_w = to_wide(RUN_SUBKEY);
        let name_w = to_wide(value_name);
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            ) != WIN32_ERROR(0)
            {
                return None;
            }
            let mut value_type = REG_VALUE_TYPE::default();
            let mut byte_len: u32 = 0;
            let q1 = RegQueryValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut value_type),
                None,
                Some(&mut byte_len),
            );
            if q1 != WIN32_ERROR(0)
                || byte_len < 2
                || (value_type != REG_SZ && value_type != REG_EXPAND_SZ)
            {
                let _ = RegCloseKey(hkey);
                return None;
            }
            let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
            let mut read_len = (buf.len() * 2) as u32;
            let q2 = RegQueryValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut value_type),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut read_len),
            );
            let _ = RegCloseKey(hkey);
            if q2 != WIN32_ERROR(0) {
                return None;
            }
            let u16_len = (read_len as usize / 2).min(buf.len());
            let slice = &buf[..u16_len];
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let val = String::from_utf16_lossy(&slice[..end]);
            (!val.trim().is_empty()).then_some(val)
        }
    }

    #[cfg(windows)]
    pub fn delete_hkcu_run_value(value_name: &str) -> Result<(), String> {
        let subkey_w = to_wide(RUN_SUBKEY);
        let name_w = to_wide(value_name);
        unsafe {
            let mut hkey = HKEY::default();
            let open_err = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_WRITE,
                &mut hkey,
            );
            if open_err == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            if open_err != WIN32_ERROR(0) {
                return Err(format!("无法打开开机自启注册表项 (Win32 error {})", open_err.0));
            }
            let del_err = RegDeleteValueW(hkey, PCWSTR(name_w.as_ptr()));
            let _ = RegCloseKey(hkey);
            if del_err != WIN32_ERROR(0) && del_err != ERROR_FILE_NOT_FOUND {
                return Err(format!("移除开机自启注册表项失败 (Win32 error {})", del_err.0));
            }
        }
        Ok(())
    }

    pub fn set_autostart(enabled: bool) -> Result<(), String> {
        #[cfg(windows)]
        {
            if enabled {
                let exe = std::env::current_exe()
                    .map_err(|e| format!("无法获取程序路径: {e}"))?;
                let cmd = format!("\"{}\" --minimized", exe.display());
                write_hkcu_run_value(APP_VALUE_NAME, &cmd)
            } else {
                delete_hkcu_run_value(APP_VALUE_NAME)
            }
        }
        #[cfg(not(windows))]
        {
            let _ = enabled;
            Ok(())
        }
    }

    pub fn is_autostart_enabled() -> bool {
        #[cfg(windows)]
        {
            read_hkcu_run_value(APP_VALUE_NAME).is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}
