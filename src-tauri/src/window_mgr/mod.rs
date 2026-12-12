use crate::capture::capture_virtual_screen;
use crate::state::{AppState, PinData};
use std::sync::atomic::Ordering;
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder,
    WindowEvent,
};
use uuid::Uuid;

#[cfg(windows)]
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{
        SetForegroundWindow, SetWindowPos, HWND_TOPMOST, SWP_SHOWWINDOW,
    },
};

struct CapturingGuard {
    app: AppHandle,
}

impl Drop for CapturingGuard {
    fn drop(&mut self) {
        let state = self.app.state::<AppState>();
        state.capturing.store(false, Ordering::SeqCst);
    }
}

/// Spawns `trigger_capture` safely on the async runtime (safe to invoke from tray / global shortcut callbacks).
pub fn spawn_trigger_capture(app: AppHandle, mode: String) {
    tauri::async_runtime::spawn(async move {
        if let Err(err) = trigger_capture(&app, mode).await {
            eprintln!("[PinTrans] trigger_capture failed: {err}");
        }
    });
}

pub async fn trigger_capture(app: &AppHandle, mode: String) -> Result<(), String> {
    {
        let state = app.state::<AppState>();
        if state
            .capturing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(());
        }
    }
    let _guard = CapturingGuard { app: app.clone() };

    let was_visible = app
        .get_webview_window("capture")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);

    if let Some(cap_win) = app.get_webview_window("capture") {
        if was_visible {
            let _ = cap_win.hide();
        }
    } else {
        return Err("Pre-warmed capture window not found".to_string());
    }

    if was_visible {
        // Brief async yield to ensure DWM has hidden our overlay before capturing desktop
        tokio::time::sleep(std::time::Duration::from_millis(24)).await;
    }

    let session = tokio::task::spawn_blocking(move || capture_virtual_screen(mode))
        .await
        .map_err(|e| format!("Capture worker panicked: {e}"))??;

    let meta = session.meta.clone();
    let session_id = meta.session_id.clone();

    {
        let state = app.state::<AppState>();
        let mut guard = state.capture.write();
        *guard = Some(session);
    }

    if let Some(cap_win) = app.get_webview_window("capture") {
        let _ = cap_win.set_position(PhysicalPosition::new(meta.origin_x, meta.origin_y));
        let _ = cap_win.set_size(PhysicalSize::new(meta.width, meta.height));
        let _ = app.emit_to("capture", "capture:ready", &meta);

        // Safety watchdog: if frontend fails to ack within 400ms, show the overlay anyway so capture never hangs invisibly
        let app_fallback = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            let still_same = {
                let state = app_fallback.state::<AppState>();
                let guard = state.capture.read();
                guard
                    .as_ref()
                    .map(|s| s.meta.session_id == session_id)
                    .unwrap_or(false)
            };
            if still_same {
                let is_vis = app_fallback
                    .get_webview_window("capture")
                    .and_then(|w| w.is_visible().ok())
                    .unwrap_or(false);
                if !is_vis {
                    show_capture_window(&app_fallback);
                }
            }
        });
    } else {
        return Err("Pre-warmed capture window not found".to_string());
    }

    Ok(())
}

pub fn show_capture_window(app: &AppHandle) {
    let bounds = {
        let state = app.state::<AppState>();
        let guard = state.capture.read();
        guard
            .as_ref()
            .map(|s| (s.meta.origin_x, s.meta.origin_y, s.meta.width, s.meta.height))
    };

    let Some((origin_x, origin_y, width, height)) = bounds else {
        return;
    };

    if let Some(cap_win) = app.get_webview_window("capture") {
        let _ = cap_win.set_position(PhysicalPosition::new(origin_x, origin_y));
        let _ = cap_win.set_size(PhysicalSize::new(width, height));
        let _ = cap_win.show();
        let _ = cap_win.set_always_on_top(true);

        #[cfg(windows)]
        if let Ok(raw_hwnd) = cap_win.hwnd() {
            unsafe {
                let hwnd = HWND(raw_hwnd.0);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    origin_x,
                    origin_y,
                    width as i32,
                    height as i32,
                    SWP_SHOWWINDOW,
                );
                let _ = SetForegroundWindow(hwnd);
            }
        }

        let _ = cap_win.set_focus();
    }
}

pub fn dismiss_capture(app: &AppHandle) {
    {
        let state = app.state::<AppState>();
        let mut guard = state.capture.write();
        *guard = None;
    }
    if let Some(cap_win) = app.get_webview_window("capture") {
        let _ = cap_win.hide();
        let _ = app.emit_to("capture", "capture:clear", ());
    }
}

/// Must be called from an async Tauri command (worker thread), NEVER synchronously from the main UI thread on Windows.
pub fn create_pin_window(
    app: &AppHandle,
    original_png: Vec<u8>,
    translated_png: Option<Vec<u8>>,
    phys_x: i32,
    phys_y: i32,
    phys_w: u32,
    phys_h: u32,
) -> Result<String, String> {
    let pin_id = Uuid::new_v4().to_string();
    let label = format!("pin-{pin_id}");

    // Resolve monitor DPI scale factor before dismissing capture session
    let scale = {
        let state = app.state::<AppState>();
        let guard = state.capture.read();
        guard
            .as_ref()
            .map(|c| {
                let cx = phys_x - c.meta.origin_x + (phys_w as i32 / 2);
                let cy = phys_y - c.meta.origin_y + (phys_h as i32 / 2);
                c.meta
                    .monitors
                    .iter()
                    .find(|m| {
                        cx >= m.x
                            && cx <= m.x + m.width as i32
                            && cy >= m.y
                            && cy <= m.y + m.height as i32
                    })
                    .map(|m| m.scale_factor)
                    .unwrap_or(c.meta.primary_scale)
            })
            .unwrap_or(1.0)
            .max(1.0)
    };

    // Hide capture overlay immediately so the new always-on-top pin appears cleanly above desktop
    dismiss_capture(app);

    let clamped_phys_w = phys_w.clamp(80, 3200);
    let clamped_phys_h = phys_h.clamp(60, 2000);
    let logical_w = (clamped_phys_w as f64 / scale).clamp(80.0, 1800.0);
    let logical_h = (clamped_phys_h as f64 / scale).clamp(60.0, 1200.0);

    {
        let state = app.state::<AppState>();
        state.pins.write().insert(
            pin_id.clone(),
            PinData {
                id: pin_id.clone(),
                width: clamped_phys_w,
                height: clamped_phys_h,
                original_png,
                translated_png,
            },
        );
    }

    let url = WebviewUrl::App(format!("index.html?view=pin&id={pin_id}").into());

    let win = WebviewWindowBuilder::new(app, &label, url)
        .title("PinTrans Pin")
        .inner_size(logical_w, logical_h)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .shadow(true)
        .visible(false)
        .build()
        .map_err(|e| {
            let state = app.state::<AppState>();
            state.pins.write().remove(&pin_id);
            format!("Failed to create pin window: {e}")
        })?;

    let _ = win.set_position(PhysicalPosition::new(phys_x, phys_y));
    let _ = win.set_size(PhysicalSize::new(clamped_phys_w, clamped_phys_h));
    let _ = win.show();
    let _ = win.set_focus();

    let app_clone = app.clone();
    let pin_id_clone = pin_id.clone();
    win.on_window_event(move |event| {
        if let WindowEvent::Destroyed = event {
            let state = app_clone.state::<AppState>();
            state.pins.write().remove(&pin_id_clone);
        }
    });

    // Forward native pin context menu selections strictly to the target pin window (never broadcast)
    let pin_label = label.clone();
    let app_menu = app.clone();
    win.on_menu_event(move |_w, event| {
        let _ = app_menu.emit_to(&pin_label, "pin:menu-action", event.id().as_ref());
    });

    Ok(pin_id)
}

/// Shows an unclipped native Windows 11 popup menu anchored cleanly outside small pin bounds.
pub fn show_pin_context_menu(
    app: &AppHandle,
    id: &str,
    has_translated: bool,
    lang: &str,
) -> Result<(), String> {
    let label = format!("pin-{id}");
    let win = app
        .get_webview_window(&label)
        .ok_or_else(|| "Pin window not found".to_string())?;

    let en = lang == "en-US";
    let mut items: Vec<Box<dyn tauri::menu::IsMenuItem<tauri::Wry>>> = Vec::new();

    if has_translated {
        items.push(Box::new(
            MenuItem::with_id(
                app,
                "toggle_translated",
                if en {
                    "Toggle Original / Translated\tTab"
                } else {
                    "切换原图 / 译图\tTab"
                },
                true,
                None::<&str>,
            )
            .map_err(|e| e.to_string())?,
        ));
    }

    items.push(Box::new(
        MenuItem::with_id(
            app,
            "ocr",
            if en {
                "OCR Select Text\tO"
            } else {
                "OCR 识别选字\tO"
            },
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?,
    ));
    items.push(Box::new(
        MenuItem::with_id(
            app,
            "translate",
            if en {
                "In-Place Translate\tT"
            } else {
                "原位覆盖翻译\tT"
            },
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?,
    ));
    items.push(Box::new(
        PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?,
    ));
    items.push(Box::new(
        MenuItem::with_id(
            app,
            "copy",
            if en {
                "Copy Image\tCtrl+C"
            } else {
                "复制图片\tCtrl+C"
            },
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?,
    ));
    items.push(Box::new(
        MenuItem::with_id(
            app,
            "save",
            if en {
                "Save As...\tCtrl+S"
            } else {
                "另存为...\tCtrl+S"
            },
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?,
    ));
    items.push(Box::new(
        PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?,
    ));
    items.push(Box::new(
        MenuItem::with_id(
            app,
            "reset",
            if en {
                "Reset Zoom & Opacity\t1:1"
            } else {
                "重置缩放与透明度\t1:1"
            },
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?,
    ));
    items.push(Box::new(
        MenuItem::with_id(
            app,
            "close",
            if en {
                "Close Pin\tEsc"
            } else {
                "关闭贴图\tEsc"
            },
            true,
            None::<&str>,
        )
        .map_err(|e| e.to_string())?,
    ));

    let refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> =
        items.iter().map(|b| b.as_ref()).collect();
    let menu = Menu::with_items(app, &refs).map_err(|e| e.to_string())?;
    win.popup_menu(&menu).map_err(|e| e.to_string())
}

pub fn close_pin_window(app: &AppHandle, id: &str) {
    let state = app.state::<AppState>();
    state.pins.write().remove(id);

    let label = format!("pin-{id}");
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.destroy();
    }
}

pub fn open_settings_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("settings") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

pub fn quit_cleanly(app: &AppHandle) {
    for (_label, win) in app.webview_windows() {
        let _ = win.destroy();
    }
    app.exit(0);
}
