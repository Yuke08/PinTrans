#[cfg(not(windows))]
use crate::capture::capture_virtual_screen;
#[cfg(windows)]
use crate::capture::capture_virtual_screen_into;
use crate::capture::{get_virtual_screen_bounds, prewarm_dxgi};
#[cfg(windows)]
use crate::state::SharedCaptureBuffer;
use crate::state::{AppState, PinData, PinMeta};
#[cfg(windows)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::sync::Arc;
#[cfg(not(windows))]
use tauri::{PhysicalPosition, PhysicalSize};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use uuid::Uuid;

#[cfg(windows)]
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Environment12, ICoreWebView2_17, COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
};
#[cfg(windows)]
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::{
        Dwm::{
            DwmFlush, DwmSetWindowAttribute, DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
        },
        Gdi::ClientToScreen,
    },
    UI::WindowsAndMessaging::{
        GetClientRect, GetWindowLongW, GetWindowRect, SetForegroundWindow, SetWindowLongW,
        SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    },
};
#[cfg(windows)]
use windows_core::{Interface as ComInterface, PCWSTR as ComPcwstr};

#[cfg(windows)]
static SHARED_BUF_GEN: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
unsafe fn set_window_passthrough(hwnd: HWND, passthrough: bool) {
    let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    let mask = WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0;
    let next = if passthrough {
        style | mask
    } else {
        style & !mask
    };
    if next != style {
        let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, next as i32);
    }
}

/// Ensures a persistent zero-copy WebView2 SharedBuffer of at least `needed_bytes` is mapped
/// into the `capture` WebView. Reuses the existing buffer with 0ms overhead on subsequent captures.
#[cfg(windows)]
async fn ensure_shared_capture_buffer(
    app: &AppHandle,
    cap_win: &WebviewWindow,
    needed_bytes: usize,
) -> Option<Arc<SharedCaptureBuffer>> {
    if needed_bytes == 0 {
        return None;
    }
    {
        let state = app.state::<AppState>();
        let guard = state.shared_capture_buf.read();
        if let Some(existing) = guard.as_ref() {
            if existing.capacity() >= needed_bytes {
                return Some(existing.clone());
            }
        }
    }

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<Arc<SharedCaptureBuffer>>>();
    let app_for_cb = app.clone();
    let res = cap_win.with_webview(move |wv| {
        // Re-check inside the main-thread callback so concurrent callers (startup prewarm vs
        // immediate F1) never allocate duplicate buffers or replace a newly-created one.
        {
            let state = app_for_cb.state::<AppState>();
            let guard = state.shared_capture_buf.read();
            if let Some(existing) = guard.as_ref() {
                if existing.capacity() >= needed_bytes {
                    let _ = tx.send(Some(existing.clone()));
                    return;
                }
            }
        }

        let created = (|| -> Result<Arc<SharedCaptureBuffer>, String> {
            unsafe {
                let env12: ICoreWebView2Environment12 = wv
                    .environment()
                    .cast()
                    .map_err(|e| format!("Cast ICoreWebView2Environment12 failed: {e}"))?;
                let core_wv2 = wv
                    .controller()
                    .CoreWebView2()
                    .map_err(|e| format!("CoreWebView2 failed: {e}"))?;
                let core_wv2_17: ICoreWebView2_17 = core_wv2
                    .cast()
                    .map_err(|e| format!("Cast ICoreWebView2_17 failed: {e}"))?;

                let shared_buf = env12
                    .CreateSharedBuffer(needed_bytes as u64)
                    .map_err(|e| format!("CreateSharedBuffer({needed_bytes}) failed: {e}"))?;

                let mut ptr: *mut u8 = std::ptr::null_mut();
                shared_buf
                    .Buffer(&mut ptr)
                    .map_err(|e| format!("SharedBuffer::Buffer failed: {e}"))?;
                if ptr.is_null() {
                    let _ = shared_buf.Close();
                    return Err("SharedBuffer pointer was null".to_string());
                }

                // Pre-fault pages once during buffer creation so first F1 capture has zero OS page-fault stall
                std::ptr::write_bytes(ptr, 0, needed_bytes);

                let gen = SHARED_BUF_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                let json = format!(
                    r#"{{"kind":"capture-buffer","gen":{gen},"byteLength":{needed_bytes}}}"#
                );
                let mut wide: Vec<u16> = json.encode_utf16().collect();
                wide.push(0);

                if let Err(e) = core_wv2_17.PostSharedBufferToScript(
                    &shared_buf,
                    COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
                    ComPcwstr(wide.as_ptr()),
                ) {
                    let _ = shared_buf.Close();
                    return Err(format!("PostSharedBufferToScript failed: {e}"));
                }

                let arc = Arc::new(SharedCaptureBuffer::new(shared_buf, ptr, needed_bytes, gen));
                {
                    let state = app_for_cb.state::<AppState>();
                    let mut guard = state.shared_capture_buf.write();
                    // Old Arc (if any) closes its COM SharedBuffer safely in Drop once all active
                    // capture sessions holding a clone release it (zero use-after-unmap).
                    let _ = guard.replace(arc.clone());
                }
                Ok(arc)
            }
        })();

        match created {
            Ok(arc) => {
                let _ = tx.send(Some(arc));
            }
            Err(err) => {
                eprintln!("[PinTrans] SharedBuffer unavailable (falling back to protocol): {err}");
                let _ = tx.send(None);
            }
        }
    });

    if res.is_err() {
        return None;
    }
    rx.await.ok().flatten()
}

struct CapturingGuard {
    app: AppHandle,
}

impl Drop for CapturingGuard {
    fn drop(&mut self) {
        let state = self.app.state::<AppState>();
        state.capturing.store(false, Ordering::SeqCst);
    }
}

/// Disables Windows 11 DWM open/close animations (eliminating ~180ms fade/zoom lag)
/// and optionally disables rounded corners (for full-screen capture overlay).
#[cfg(windows)]
fn configure_instant_window(win: &WebviewWindow, disable_rounded_corners: bool) {
    if let Ok(raw_hwnd) = win.hwnd() {
        unsafe {
            let hwnd = HWND(raw_hwnd.0);
            let disable_anim: u32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                &disable_anim as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );
            if disable_rounded_corners {
                let no_round: u32 = DWMWCP_DONOTROUND.0 as u32;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &no_round as *const u32 as *const _,
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
}

#[cfg(not(windows))]
fn configure_instant_window(_win: &WebviewWindow, _disable_rounded_corners: bool) {}

/// Computes outer window coordinates so the window's *client area* (actual WebView content)
/// aligns 1:1 with exact physical screen coordinates `(x, y, w, h)` even when Windows adds
/// invisible shadow/frame borders around frameless `.shadow(true)` windows.
#[cfg(windows)]
unsafe fn client_to_outer_rect(hwnd: HWND, x: i32, y: i32, w: u32, h: u32) -> (i32, i32, i32, i32) {
    let mut win_rect = RECT::default();
    let mut cli_rect = RECT::default();
    let mut cli_origin = POINT { x: 0, y: 0 };
    if GetWindowRect(hwnd, &mut win_rect).is_ok()
        && GetClientRect(hwnd, &mut cli_rect).is_ok()
        && ClientToScreen(hwnd, &mut cli_origin).as_bool()
    {
        let outer_w = win_rect.right - win_rect.left;
        let outer_h = win_rect.bottom - win_rect.top;
        let cli_w = cli_rect.right - cli_rect.left;
        let cli_h = cli_rect.bottom - cli_rect.top;
        if outer_w > 0 && outer_h > 0 && cli_w > 0 && cli_h > 0 {
            let inset_l = cli_origin.x - win_rect.left;
            let inset_t = cli_origin.y - win_rect.top;
            let extra_w = (outer_w - cli_w).max(0);
            let extra_h = (outer_h - cli_h).max(0);
            return (
                x - inset_l,
                y - inset_t,
                (w as i32) + extra_w,
                (h as i32) + extra_h,
            );
        }
    }
    (x, y, w as i32, h as i32)
}

/// Cloaks or uncloaks a window in Windows DWM.
/// When cloaked (`true`), DWM suppresses all visual composition of the HWND (including WebView2
/// DirectComposition child swapchains) while keeping the window logically visible so Chromium's
/// compositor and `requestAnimationFrame` run at full frame rate before atomic uncloak.
#[cfg(windows)]
unsafe fn set_window_cloaked(hwnd: HWND, cloaked: bool) {
    let val: u32 = if cloaked { 1 } else { 0 };
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CLOAK,
        &val as *const u32 as *const _,
        std::mem::size_of::<u32>() as u32,
    );
}

/// Prepares the capture overlay as cloaked + logically visible at exact physical screen bounds so
/// WebView2's GPU compositor wakes up and paints the decoded screenshot off-screen with zero flash.
async fn prepare_cloaked_capture_window(
    app: &AppHandle,
    win: &WebviewWindow,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    bounds_changed: bool,
) {
    #[cfg(windows)]
    {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let win_clone = win.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(raw_hwnd) = win_clone.hwnd() {
                unsafe {
                    let hwnd = HWND(raw_hwnd.0);
                    // Cloak BEFORE making visible so DWM never composites an unpainted/stale surface
                    set_window_cloaked(hwnd, true);
                    // Ensure capture window accepts input (in case startup cloaked prewarm set passthrough)
                    set_window_passthrough(hwnd, false);
                    let flags = SWP_NOACTIVATE;
                    let (ox, oy, ow, oh) = client_to_outer_rect(hwnd, x, y, w, h);
                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, ox, oy, ow, oh, flags);
                    if bounds_changed {
                        let (ox2, oy2, ow2, oh2) = client_to_outer_rect(hwnd, x, y, w, h);
                        let _ = SetWindowPos(hwnd, HWND_TOPMOST, ox2, oy2, ow2, oh2, flags);
                    }
                }
            }
            let _ = tx.send(());
        });
        let _ = rx.await;
    }
    #[cfg(not(windows))]
    {
        let _ = (app, bounds_changed);
        let _ = win.set_position(PhysicalPosition::new(x, y));
        let _ = win.set_size(PhysicalSize::new(w, h));
    }

    // Now wake Tauri/tao + WebView2 (IsVisible = TRUE) while DWMWA_CLOAK = 1 keeps it 100% invisible
    let _ = win.show();
}

/// Atomically uncloaks a previously painted capture window.
/// Because the frontend already awaited committed GPU paint (2x rAF) while cloaked + logically
/// visible, the DirectComposition frame is already latched and uncloaking is instant (~1ms).
async fn reveal_cloaked_capture_window(
    app: &AppHandle,
    win: &WebviewWindow,
    _x: i32,
    _y: i32,
    _w: u32,
    _h: u32,
) {
    #[cfg(windows)]
    {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let win_clone = win.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(raw_hwnd) = win_clone.hwnd() {
                unsafe {
                    let hwnd = HWND(raw_hwnd.0);
                    set_window_passthrough(hwnd, false);
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
                    );
                    // Wait for DWM to latch WebView2's committed DirectComposition frame before uncloaking
                    let _ = DwmFlush();
                    set_window_cloaked(hwnd, false);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            let _ = tx.send(());
        });
        let _ = rx.await;
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        let _ = win.show();
        let _ = win.set_position(PhysicalPosition::new(_x, _y));
        let _ = win.set_size(PhysicalSize::new(_w, _h));
    }

    let _ = win.set_focus();
    let wv: &tauri::Webview = win.as_ref();
    let _ = wv.set_focus();
}

/// Moves and sizes a hidden window atomically in physical screen pixels on the main UI thread.
/// Calling SetWindowPos twice handles cross-monitor DPI changes where Windows sends WM_DPICHANGED.
fn set_window_physical_bounds_hidden(
    app: &AppHandle,
    win: &WebviewWindow,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
) {
    #[cfg(windows)]
    {
        let win_clone = win.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(raw_hwnd) = win_clone.hwnd() {
                unsafe {
                    let hwnd = HWND(raw_hwnd.0);
                    let flags = SWP_NOACTIVATE | SWP_NOZORDER;
                    let (ox, oy, ow, oh) = client_to_outer_rect(hwnd, x, y, w, h);
                    let _ = SetWindowPos(hwnd, HWND::default(), ox, oy, ow, oh, flags);
                    let (ox2, oy2, ow2, oh2) = client_to_outer_rect(hwnd, x, y, w, h);
                    let _ = SetWindowPos(hwnd, HWND::default(), ox2, oy2, ow2, oh2, flags);
                }
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        let _ = win.set_position(PhysicalPosition::new(x, y));
        let _ = win.set_size(PhysicalSize::new(w, h));
    }
}

/// Shows a window atomically at exact physical client coordinates on top and forces reliable keyboard focus.
/// IMPORTANT: Always calls `win.show()` so Tauri/tao's internal `WindowFlags::VISIBLE` and
/// WebView2's `ICoreWebView2Controller::IsVisible` stay synchronized (otherwise `win.hide()` and
/// `win.set_focus()` become no-ops in tao!).
fn activate_window_topmost(app: &AppHandle, win: &WebviewWindow, x: i32, y: i32, w: u32, h: u32) {
    // 1. Sync Tauri/tao/WebView2 visibility & z-order flags
    let _ = win.show();
    let _ = win.set_always_on_top(true);

    // 2. Enforce exact physical client bounds on the main UI thread (in FIFO order right after win.show())
    #[cfg(windows)]
    {
        let win_clone = win.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(raw_hwnd) = win_clone.hwnd() {
                unsafe {
                    let hwnd = HWND(raw_hwnd.0);
                    let (ox, oy, ow, oh) = client_to_outer_rect(hwnd, x, y, w, h);
                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, ox, oy, ow, oh, SWP_SHOWWINDOW);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        let _ = win.set_position(PhysicalPosition::new(x, y));
        let _ = win.set_size(PhysicalSize::new(w, h));
    }

    // 3. Activate keyboard focus on BOTH outer HWND and inner WebView2 controller (MoveFocus)
    let _ = win.set_focus();
    let wv: &tauri::Webview = win.as_ref();
    let _ = wv.set_focus();
}

/// Pre-configures the hidden capture window at startup (DWM instant mode + virtual screen sizing),
/// initializes DXGI Desktop Duplication in the background, and warms up a standby pin window.
pub fn prewarm_windows(app: &AppHandle) {
    if let Some(cap_win) = app.get_webview_window("capture") {
        configure_instant_window(&cap_win, true);
        if let Some((x, y, w, h)) = get_virtual_screen_bounds() {
            set_window_physical_bounds_hidden(app, &cap_win, x, y, w, h);
            let state = app.state::<AppState>();
            *state.capture_bounds.write() = Some((x, y, w, h));
        }
    }

    // Initialize DXGI Desktop Duplication off the main thread so the very first F1 is ~5ms
    tauri::async_runtime::spawn_blocking(|| {
        prewarm_dxgi();
    });

    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        // Let settings + capture GPU prewarm complete first, and never build standby pin during active capture
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        loop {
            let busy = {
                let st = app_clone.state::<AppState>();
                st.capturing.load(Ordering::SeqCst) || st.capture.read().is_some()
            };
            if !busy {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        ensure_standby_pin(&app_clone);
    });
}

/// Called once CaptureOverlay has mounted and registered its WebView2 SharedBuffer + event listeners.
/// Pre-allocates the SharedBuffer and briefly wakes the DWM-cloaked, click-through capture window
/// so Chromium creates its full-screen DirectComposition swapchain & WebGL2 pipeline before first F1.
pub async fn on_capture_overlay_mounted(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.capture_prewarmed.swap(true, Ordering::SeqCst) {
        return;
    }

    let Some(cap_win) = app.get_webview_window("capture") else {
        return;
    };
    let Some((x, y, w, h)) = get_virtual_screen_bounds() else {
        return;
    };

    #[cfg(windows)]
    {
        let byte_len = (w as usize) * (h as usize) * 4;
        let _ = ensure_shared_capture_buffer(app, &cap_win, byte_len).await;
    }

    // If user already triggered capture, do not touch visibility
    if state.capturing.load(Ordering::SeqCst) || state.capture.read().is_some() {
        return;
    }

    #[cfg(windows)]
    {
        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
        let win_clone = cap_win.clone();
        let app_check = app.clone();
        let _ = app.run_on_main_thread(move || {
            let st = app_check.state::<AppState>();
            if st.capturing.load(Ordering::SeqCst) || st.capture.read().is_some() {
                let _ = tx.send(false);
                return;
            }
            if let Ok(raw_hwnd) = win_clone.hwnd() {
                unsafe {
                    let hwnd = HWND(raw_hwnd.0);
                    set_window_cloaked(hwnd, true);
                    set_window_passthrough(hwnd, true);
                    let (ox, oy, ow, oh) = client_to_outer_rect(hwnd, x, y, w, h);
                    // Place cloaked+passthrough window on HWND_TOPMOST briefly so Chromium never
                    // marks it occluded and executes rAF + DirectComposition swapchain creation immediately
                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, ox, oy, ow, oh, SWP_NOACTIVATE);
                }
            }
            let _ = tx.send(true);
        });
        if !rx.await.unwrap_or(false) {
            return;
        }
    }

    if state.capturing.load(Ordering::SeqCst) || state.capture.read().is_some() {
        return;
    }

    // Wake WebView2 compositor while 100% cloaked & click-through so GPU swapchain + WebGL2 warm up
    let _ = cap_win.show();
    let _ = app.emit_to(
        "capture",
        "capture:prewarm",
        serde_json::json!({ "width": w, "height": h }),
    );

    // Safety fallback: hide the cloaked prewarm window if frontend ack doesn't arrive within 1200ms
    let app_fb = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        finish_capture_prewarm(&app_fb).await;
    });
}

/// Finishes invisible startup GPU prewarming by hiding the cloaked capture window (unless active).
pub async fn finish_capture_prewarm(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.capturing.load(Ordering::SeqCst) || state.capture.read().is_some() {
        return;
    }
    let Some(cap_win) = app.get_webview_window("capture") else {
        return;
    };
    if !cap_win.is_visible().unwrap_or(false) {
        return;
    }

    #[cfg(windows)]
    {
        let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
        let win_clone = cap_win.clone();
        let app_check = app.clone();
        let _ = app.run_on_main_thread(move || {
            let st = app_check.state::<AppState>();
            if st.capturing.load(Ordering::SeqCst) || st.capture.read().is_some() {
                let _ = tx.send(false);
                return;
            }
            if let Ok(raw_hwnd) = win_clone.hwnd() {
                unsafe {
                    let hwnd = HWND(raw_hwnd.0);
                    set_window_cloaked(hwnd, true);
                    set_window_passthrough(hwnd, false);
                }
            }
            let _ = tx.send(true);
        });
        if !rx.await.unwrap_or(false) {
            return;
        }
    }

    // Re-check before hiding so we never hide an active capture session
    if state.capturing.load(Ordering::SeqCst) || state.capture.read().is_some() {
        return;
    }
    let _ = cap_win.hide();
}

fn attach_pin_window_handlers(app: &AppHandle, win: &WebviewWindow, label: String) {
    let app_destroy = app.clone();
    let label_destroy = label.clone();
    win.on_window_event(move |event| {
        if let WindowEvent::Destroyed = event {
            let state = app_destroy.state::<AppState>();
            state
                .pins
                .write()
                .retain(|_, p| p.window_label != label_destroy);
            let mut standby = state.standby_pin_label.write();
            if standby.as_deref() == Some(label_destroy.as_str()) {
                *standby = None;
                state.standby_pin_ready.store(false, Ordering::SeqCst);
            }
        }
    });

    // Forward native pin context menu selections strictly to this pin window
    let app_menu = app.clone();
    win.on_menu_event(move |_w, event| {
        let _ = app_menu.emit_to(&label, "pin:menu-action", event.id().as_ref());
    });
}

/// Ensures one pre-warmed hidden pin WebView2 window is ready in the pool.
/// Must be called off the main UI thread (e.g. from async runtime / Tauri async command).
pub fn ensure_standby_pin(app: &AppHandle) {
    {
        let state = app.state::<AppState>();
        let standby = state.standby_pin_label.read();
        if let Some(existing) = standby.as_deref() {
            if app.get_webview_window(existing).is_some() {
                return;
            }
        }
    }

    let label = format!("pin-pool-{}", Uuid::new_v4());
    let url = WebviewUrl::App("index.html?view=pin&standby=1".into());

    // Reserve slot before building to avoid concurrent duplicate standby spawns
    {
        let state = app.state::<AppState>();
        let mut standby = state.standby_pin_label.write();
        if let Some(existing) = standby.as_deref() {
            if app.get_webview_window(existing).is_some() {
                return;
            }
        }
        *standby = Some(label.clone());
        state.standby_pin_ready.store(false, Ordering::SeqCst);
    }

    match WebviewWindowBuilder::new(app, &label, url)
        .title("PinTrans Pin")
        .inner_size(320.0, 200.0)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .shadow(true)
        .focused(false)
        .visible(false)
        .build()
    {
        Ok(win) => {
            configure_instant_window(&win, false);
            attach_pin_window_handlers(app, &win, label);
        }
        Err(err) => {
            eprintln!("[PinTrans] Failed to prewarm standby pin window: {err}");
            let state = app.state::<AppState>();
            let mut standby = state.standby_pin_label.write();
            if standby.as_deref() == Some(label.as_str()) {
                *standby = None;
            }
        }
    }
}

pub fn mark_standby_pin_ready(app: &AppHandle, label: &str) {
    let state = app.state::<AppState>();
    let standby = state.standby_pin_label.read();
    if standby.as_deref() == Some(label) {
        state.standby_pin_ready.store(true, Ordering::SeqCst);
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

    let cap_win = app
        .get_webview_window("capture")
        .ok_or_else(|| "Pre-warmed capture window not found".to_string())?;

    let prev_was_revealed = {
        let state = app.state::<AppState>();
        let mut guard = state.capture.write();
        let was_rev = guard.as_ref().map(|s| s.revealed).unwrap_or(false);
        // Clear previous session BEFORE writing new pixels into SharedCaptureBuffer
        *guard = None;
        was_rev
    };
    let skip_hwnd: Option<isize> = {
        #[cfg(windows)]
        {
            cap_win.hwnd().ok().map(|h| h.0 as isize)
        }
        #[cfg(not(windows))]
        {
            None
        }
    };

    if prev_was_revealed {
        #[cfg(windows)]
        {
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            let win_clone = cap_win.clone();
            let _ = app.run_on_main_thread(move || {
                if let Ok(raw_hwnd) = win_clone.hwnd() {
                    unsafe {
                        set_window_cloaked(HWND(raw_hwnd.0), true);
                        let _ = DwmFlush();
                    }
                }
                let _ = tx.send(());
            });
            let _ = rx.await;
        }
        let _ = cap_win.hide();
    }

    let initial_bounds = get_virtual_screen_bounds();

    #[cfg(windows)]
    let shared_buf = {
        let overlay_mounted = app.state::<AppState>().capture_prewarmed.load(Ordering::SeqCst);
        if overlay_mounted {
            if let Some((_, _, vw, vh)) = initial_bounds {
                ensure_shared_capture_buffer(app, &cap_win, (vw as usize) * (vh as usize) * 4).await
            } else {
                None
            }
        } else {
            None
        }
    };

    // Wake the DWM-cloaked capture WebView BEFORE running DXGI capture so WebView2 resumes from
    // IsVisible=FALSE in parallel with screen capture (cloaked windows are excluded by DWM).
    if let Some((bx, by, bw, bh)) = initial_bounds {
        let bounds_changed_pre = {
            let state = app.state::<AppState>();
            let prev = state.capture_bounds.read();
            *prev != Some((bx, by, bw, bh))
        };
        prepare_cloaked_capture_window(app, &cap_win, bx, by, bw, bh, bounds_changed_pre).await;
    }

    let session = tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            capture_virtual_screen_into(mode, skip_hwnd, shared_buf)
        }
        #[cfg(not(windows))]
        {
            capture_virtual_screen(mode, skip_hwnd)
        }
    })
    .await
    .map_err(|e| format!("Capture worker panicked: {e}"))??;

    let meta = session.meta.clone();
    let session_id = meta.session_id.clone();
    let new_bounds = (meta.origin_x, meta.origin_y, meta.width, meta.height);

    let bounds_changed = {
        let state = app.state::<AppState>();
        {
            let mut guard = state.capture.write();
            *guard = Some(session);
        }
        let mut prev = state.capture_bounds.write();
        let changed = *prev != Some(new_bounds);
        *prev = Some(new_bounds);
        changed
    };

    // Only re-adjust window bounds if virtual screen changed mid-capture or wasn't pre-positioned
    if initial_bounds != Some(new_bounds) {
        prepare_cloaked_capture_window(
            app,
            &cap_win,
            meta.origin_x,
            meta.origin_y,
            meta.width,
            meta.height,
            bounds_changed,
        )
        .await;
    }

    let _ = app.emit_to("capture", "capture:ready", &meta);

    // Safety watchdog: if frontend fails to ack within 1200ms (allowing cold WebGL2 shader compile
    // when user triggers capture immediately at launch), uncloak the overlay anyway.
    let app_fallback = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        let needs_reveal = {
            let state = app_fallback.state::<AppState>();
            let guard = state.capture.read();
            guard
                .as_ref()
                .map(|s| s.meta.session_id == session_id && !s.revealed)
                .unwrap_or(false)
        };
        if needs_reveal {
            show_capture_window(&app_fallback, Some(&session_id)).await;
        }
    });

    Ok(())
}

pub async fn show_capture_window(app: &AppHandle, expected_session_id: Option<&str>) {
    let bounds = {
        let state = app.state::<AppState>();
        let mut guard = state.capture.write();
        let Some(session) = guard.as_mut() else {
            return;
        };
        if let Some(expected) = expected_session_id {
            if session.meta.session_id != expected {
                return;
            }
        }
        if session.revealed {
            return;
        }
        session.revealed = true;
        (
            session.meta.origin_x,
            session.meta.origin_y,
            session.meta.width,
            session.meta.height,
        )
    };

    let (origin_x, origin_y, width, height) = bounds;

    if let Some(cap_win) = app.get_webview_window("capture") {
        reveal_cloaked_capture_window(app, &cap_win, origin_x, origin_y, width, height).await;
    }
}

pub fn dismiss_capture(app: &AppHandle) {
    // Clear capture session first so no pending ack/watchdog can re-show the overlay
    {
        let state = app.state::<AppState>();
        let mut guard = state.capture.write();
        *guard = None;
    }

    if let Some(cap_win) = app.get_webview_window("capture") {
        #[cfg(windows)]
        {
            let win_clone = cap_win.clone();
            let _ = app.run_on_main_thread(move || {
                if let Ok(raw_hwnd) = win_clone.hwnd() {
                    unsafe {
                        // Cloak first for single-vsync instant disappear, then hide
                        set_window_cloaked(HWND(raw_hwnd.0), true);
                    }
                }
            });
        }
        let _ = cap_win.hide();
        #[cfg(windows)]
        {
            let win_clone = cap_win.clone();
            let _ = app.run_on_main_thread(move || {
                if let Ok(raw_hwnd) = win_clone.hwnd() {
                    unsafe {
                        let _ = ShowWindow(HWND(raw_hwnd.0), SW_HIDE);
                    }
                }
            });
        }
        let _ = app.emit_to("capture", "capture:clear", ());
    }
}

/// Creates or claims a pre-warmed pin window and presents it seamlessly on top of the capture
/// selection before dismissing the capture overlay (zero blink, zero cold-boot stutter).
/// Must be called from an async Tauri command (worker thread), NEVER synchronously from the main UI thread.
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

    let clamped_phys_w = phys_w.clamp(32, 3200);
    let clamped_phys_h = phys_h.clamp(24, 2000);
    let has_translated = translated_png.is_some();

    // Try claiming our pre-warmed standby pin window for instant (<15ms) presentation
    let claimed_standby: Option<(String, WebviewWindow)> = {
        let state = app.state::<AppState>();
        if state.standby_pin_ready.load(Ordering::SeqCst) {
            let mut standby = state.standby_pin_label.write();
            if let Some(lbl) = standby.take() {
                state.standby_pin_ready.store(false, Ordering::SeqCst);
                if let Some(w) = app.get_webview_window(&lbl) {
                    Some((lbl, w))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };

    let (window_label, win, used_standby) = if let Some((lbl, w)) = claimed_standby {
        (lbl, w, true)
    } else {
        let lbl = format!("pin-{pin_id}");
        let logical_w = (clamped_phys_w as f64 / scale).clamp(32.0, 1800.0);
        let logical_h = (clamped_phys_h as f64 / scale).clamp(24.0, 1200.0);
        let url = WebviewUrl::App(format!("index.html?view=pin&id={pin_id}").into());

        let w = WebviewWindowBuilder::new(app, &lbl, url)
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
            .map_err(|e| format!("Failed to create pin window: {e}"))?;

        configure_instant_window(&w, false);
        attach_pin_window_handlers(app, &w, lbl.clone());
        (lbl, w, false)
    };

    {
        let state = app.state::<AppState>();
        state.pins.write().insert(
            pin_id.clone(),
            PinData {
                id: pin_id.clone(),
                window_label: window_label.clone(),
                phys_x,
                phys_y,
                width: clamped_phys_w,
                height: clamped_phys_h,
                original_png,
                translated_png,
                presented: false,
                pending_dismiss_capture: true,
            },
        );
    }

    // Position and size the hidden pin window accurately before the frontend decodes the image
    set_window_physical_bounds_hidden(app, &win, phys_x, phys_y, clamped_phys_w, clamped_phys_h);

    if used_standby {
        let meta = PinMeta {
            id: pin_id.clone(),
            width: clamped_phys_w,
            height: clamped_phys_h,
            has_translated,
        };
        let _ = app.emit_to(&window_label, "pin:init", &meta);
    }

    // Safety watchdog: ensure the pin is always shown and capture overlay dismissed even if decode ack stalls
    let app_fallback = app.clone();
    let pin_id_fallback = pin_id.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(380)).await;
        present_pin_window(&app_fallback, &pin_id_fallback);
    });

    Ok(pin_id)
}

/// Shows the pin window on top at exact selection coordinates, then dismisses the capture overlay
/// underneath for a 100% blink-free handoff, and replenishes the standby pin pool.
pub fn present_pin_window(app: &AppHandle, pin_id: &str) {
    let info = {
        let state = app.state::<AppState>();
        let mut pins = state.pins.write();
        let Some(pin) = pins.get_mut(pin_id) else {
            return;
        };
        if pin.presented {
            return;
        }
        pin.presented = true;
        let should_dismiss = pin.pending_dismiss_capture;
        pin.pending_dismiss_capture = false;
        (
            pin.window_label.clone(),
            pin.phys_x,
            pin.phys_y,
            pin.width,
            pin.height,
            should_dismiss,
        )
    };

    let (window_label, phys_x, phys_y, width, height, should_dismiss) = info;

    let presented_win = app.get_webview_window(&window_label);
    if let Some(ref win) = presented_win {
        activate_window_topmost(app, win, phys_x, phys_y, width, height);
    }

    if should_dismiss {
        dismiss_capture(app);
    }

    // Re-assert keyboard focus onto BOTH outer HWND and inner WebView2 DOM AFTER capture overlay
    // hides so immediate Esc / Ctrl+C / Tab shortcuts always go straight to the pin window.
    if let Some(win) = presented_win {
        let _ = win.set_focus();
        #[cfg(windows)]
        {
            let win_focus = win.clone();
            let _ = app.run_on_main_thread(move || {
                if let Ok(raw_hwnd) = win_focus.hwnd() {
                    unsafe {
                        let _ = SetForegroundWindow(HWND(raw_hwnd.0));
                    }
                }
            });
        }
        let wv: &tauri::Webview = win.as_ref();
        let _ = wv.set_focus();
    }

    // Asynchronously warm up the next standby pin window after presentation completes
    let app_pool = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        ensure_standby_pin(&app_pool);
    });
}

/// Shows an unclipped native Windows 11 popup menu anchored cleanly outside small pin bounds.
pub fn show_pin_context_menu(
    app: &AppHandle,
    id: &str,
    has_translated: bool,
    lang: &str,
) -> Result<(), String> {
    let label = {
        let state = app.state::<AppState>();
        let lbl = state
            .pins
            .read()
            .get(id)
            .map(|p| p.window_label.clone())
            .unwrap_or_else(|| format!("pin-{id}"));
        lbl
    };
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
    let label = {
        let state = app.state::<AppState>();
        let lbl = state
            .pins
            .write()
            .remove(id)
            .map(|p| p.window_label)
            .unwrap_or_else(|| format!("pin-{id}"));
        lbl
    };

    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.destroy();
    }
}

pub fn restore_settings_window_position(app: &AppHandle, win: &WebviewWindow) {
    let saved_pos = {
        let state = app.state::<AppState>();
        let pos = state.settings.read().settings_window_pos;
        pos
    };
    let Some((x, y)) = saved_pos else {
        return;
    };
    // Probe a point near the top-left titlebar (+80, +30) to verify the monitor is still attached
    if !crate::capture::is_point_on_any_monitor(x + 80, y + 30) {
        return;
    }
    #[cfg(windows)]
    {
        let win_clone = win.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(raw_hwnd) = win_clone.hwnd() {
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE;
                    let _ = SetWindowPos(
                        HWND(raw_hwnd.0),
                        HWND::default(),
                        x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
}

pub fn persist_settings_window_position(app: &AppHandle) {
    let state = app.state::<AppState>();
    let live_pos = *state.settings_last_pos.read();
    if let Some((x, y)) = live_pos {
        let mut settings = state.settings.write();
        if settings.settings_window_pos != Some((x, y)) {
            settings.settings_window_pos = Some((x, y));
            let _ = settings.save();
        }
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
    persist_settings_window_position(app);
    app.state::<AppState>().ocr.shutdown();
    for (_label, win) in app.webview_windows() {
        let _ = win.destroy();
    }
    app.exit(0);
}
