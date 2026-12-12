use crate::state::{CaptureMetadata, CaptureSession, DetectedWindow, MonitorInfo};
#[cfg(test)]
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
#[cfg(test)]
use image::ImageEncoder;
use uuid::Uuid;

#[cfg(windows)]
use windows::Win32::{
    Foundation::{BOOL, HWND, LPARAM, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{
            BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
            EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, ReleaseDC, SelectObject,
            BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HDC, HMONITOR,
            MONITORINFO, SRCCOPY,
        },
    },
    System::Threading::GetCurrentProcessId,
    UI::{
        HiDpi::{
            GetDpiForMonitor, SetProcessDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
        },
        WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetSystemMetrics, GetWindowRect, GetWindowTextLengthW,
            GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
            MONITORINFOF_PRIMARY, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        },
    },
};

#[cfg(test)]
pub fn encode_rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut png_bytes = Vec::with_capacity((width * height) as usize / 2);
    let encoder = PngEncoder::new_with_quality(
        &mut png_bytes,
        CompressionType::Fast,
        FilterType::Sub,
    );
    encoder
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("PNG encode failed: {e}"))?;
    Ok(png_bytes)
}

pub fn capture_virtual_screen(mode: String) -> Result<CaptureSession, String> {
    #[cfg(windows)]
    {
        capture_windows(mode)
    }
    #[cfg(not(windows))]
    {
        let _ = mode;
        Err("PinTrans capture is only supported on Windows 10/11".to_string())
    }
}

#[cfg(windows)]
fn capture_windows(mode: String) -> Result<CaptureSession, String> {
    unsafe {
        // Ensure physical-pixel coordinates across mixed-DPI monitors (harmless if already set)
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);

        if width <= 0 || height <= 0 {
            return Err("Invalid virtual screen dimensions".to_string());
        }

        let w = width as u32;
        let h = height as u32;

        let hdc_screen = GetDC(HWND::default());
        if hdc_screen.is_invalid() {
            return Err("Failed to acquire screen DC".to_string());
        }

        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let hbm = CreateCompatibleBitmap(hdc_screen, width, height);
        let old_obj = SelectObject(hdc_mem, hbm);

        let blt_ok = BitBlt(
            hdc_mem,
            0,
            0,
            width,
            height,
            hdc_screen,
            origin_x,
            origin_y,
            SRCCOPY | CAPTUREBLT,
        );

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default(); 1],
        };

        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            hdc_mem,
            hbm,
            0,
            h,
            Some(rgba.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        SelectObject(hdc_mem, old_obj);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(HWND::default(), hdc_screen);

        if blt_ok.is_err() || lines == 0 {
            return Err("Win32 screen BitBlt/GetDIBits failed".to_string());
        }

        // Convert BGRA -> RGBA with opaque alpha (zero PNG encoding overhead for instant overlay)
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }

        let monitors = enumerate_monitors(origin_x, origin_y);
        let primary_scale = monitors
            .iter()
            .find(|m| m.is_primary)
            .map(|m| m.scale_factor)
            .unwrap_or(1.0);
        let windows = enumerate_visible_windows(origin_x, origin_y, width, height);

        Ok(CaptureSession {
            meta: CaptureMetadata {
                session_id: Uuid::new_v4().to_string(),
                mode,
                width: w,
                height: h,
                origin_x,
                origin_y,
                primary_scale,
                monitors,
                windows,
            },
            rgba_bytes: rgba,
        })
    }
}

#[cfg(windows)]
fn enumerate_monitors(origin_x: i32, origin_y: i32) -> Vec<MonitorInfo> {
    struct MonCtx {
        origin_x: i32,
        origin_y: i32,
        list: Vec<MonitorInfo>,
    }

    unsafe extern "system" fn mon_cb(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut MonCtx);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let r = info.rcMonitor;
            ctx.list.push(MonitorInfo {
                x: r.left - ctx.origin_x,
                y: r.top - ctx.origin_y,
                width: (r.right - r.left).max(0) as u32,
                height: (r.bottom - r.top).max(0) as u32,
                scale_factor: (dpi_x as f64 / 96.0).max(1.0),
                is_primary: (info.dwFlags & MONITORINFOF_PRIMARY) != 0,
            });
        }
        BOOL(1)
    }

    let mut ctx = MonCtx {
        origin_x,
        origin_y,
        list: Vec::new(),
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(mon_cb),
            LPARAM(&mut ctx as *mut _ as isize),
        );
    }
    ctx.list
}

#[cfg(windows)]
fn enumerate_visible_windows(
    origin_x: i32,
    origin_y: i32,
    screen_w: i32,
    screen_h: i32,
) -> Vec<DetectedWindow> {
    struct WinCtx {
        origin_x: i32,
        origin_y: i32,
        screen_w: i32,
        screen_h: i32,
        self_pid: u32,
        list: Vec<DetectedWindow>,
    }

    unsafe extern "system" fn win_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut WinCtx);

        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }

        // Skip our own PinTrans windows
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == ctx.self_pid {
            return BOOL(1);
        }

        // Skip cloaked UWP / hidden desktop windows
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }

        // Skip shell desktop classes
        let mut class_buf = [0u16; 64];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        if class_len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
            if matches!(
                class_name.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Windows.UI.Core.CoreWindow"
            ) {
                return BOOL(1);
            }
        }

        // Prefer DWM extended frame bounds for crisp Win11 borderless-shadow accuracy
        let mut rect = RECT::default();
        let dwm_ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !dwm_ok && GetWindowRect(hwnd, &mut rect).is_err() {
            return BOOL(1);
        }

        let left = (rect.left - ctx.origin_x).clamp(0, ctx.screen_w);
        let top = (rect.top - ctx.origin_y).clamp(0, ctx.screen_h);
        let right = (rect.right - ctx.origin_x).clamp(0, ctx.screen_w);
        let bottom = (rect.bottom - ctx.origin_y).clamp(0, ctx.screen_h);
        let w = right - left;
        let h = bottom - top;

        if w < 48 || h < 48 {
            return BOOL(1);
        }

        let title_len = GetWindowTextLengthW(hwnd);
        let title = if title_len > 0 {
            let mut buf = vec![0u16; (title_len + 1) as usize];
            let got = GetWindowTextW(hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..got as usize])
        } else {
            String::new()
        };

        if title.is_empty() {
            return BOOL(1);
        }

        ctx.list.push(DetectedWindow {
            hwnd: hwnd.0 as isize,
            title,
            x: left,
            y: top,
            width: w as u32,
            height: h as u32,
        });

        BOOL(1)
    }

    let mut ctx = WinCtx {
        origin_x,
        origin_y,
        screen_w,
        screen_h,
        self_pid: unsafe { GetCurrentProcessId() },
        list: Vec::new(),
    };

    unsafe {
        let _ = EnumWindows(Some(win_cb), LPARAM(&mut ctx as *mut _ as isize));
    }

    ctx.list
}
