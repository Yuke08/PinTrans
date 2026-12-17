use crate::state::{CaptureMetadata, CaptureSession, DetectedWindow, MonitorInfo};
#[cfg(test)]
use crate::system::encode_rgb24_to_png;
use uuid::Uuid;

#[cfg(windows)]
use windows::Win32::{
    Foundation::{BOOL, COLORREF, HWND, LPARAM, POINT, RECT},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Gdi::{
            BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
            EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW, MonitorFromPoint, ReleaseDC,
            SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC, HMONITOR,
            MONITORINFO, MONITOR_DEFAULTTONULL, SRCCOPY,
        },
    },
    UI::{
        HiDpi::{
            GetDpiForMonitor, SetProcessDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
        },
        WindowsAndMessaging::{
            EnumChildWindows, EnumWindows, GetClassNameW, GetCursorPos, GetLayeredWindowAttributes,
            GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
            IsIconic, IsWindowVisible, GWL_EXSTYLE, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA,
            MONITORINFOF_PRIMARY, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_EX_TRANSPARENT,
        },
    },
};

pub const BMP_HEADER_SIZE: usize = 54;

#[inline]
pub fn bmp24_stride(width: u32) -> usize {
    (((width as usize) * 3) + 3) & !3
}

/// Writes a standard 54-byte 24-bit top-down BGR BMP header into `dst[..54]`.
fn write_bmp24_header(dst: &mut [u8], width: u32, height: u32, pixel_data_len: usize) {
    let file_size = (BMP_HEADER_SIZE + pixel_data_len) as u32;
    dst[0] = b'B';
    dst[1] = b'M';
    dst[2..6].copy_from_slice(&file_size.to_le_bytes());
    dst[6..10].copy_from_slice(&0u32.to_le_bytes());
    dst[10..14].copy_from_slice(&(BMP_HEADER_SIZE as u32).to_le_bytes());

    // BITMAPINFOHEADER (40 bytes)
    dst[14..18].copy_from_slice(&40u32.to_le_bytes());
    dst[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    dst[22..26].copy_from_slice(&(-(height as i32)).to_le_bytes()); // top-down DIB
    dst[26..28].copy_from_slice(&1u16.to_le_bytes()); // planes
    dst[28..30].copy_from_slice(&24u16.to_le_bytes()); // 24-bit BGR (opaque, zero alpha ambiguity)
    dst[30..34].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dst[34..38].copy_from_slice(&(pixel_data_len as u32).to_le_bytes());
    dst[38..42].copy_from_slice(&0i32.to_le_bytes());
    dst[42..46].copy_from_slice(&0i32.to_le_bytes());
    dst[46..50].copy_from_slice(&0u32.to_le_bytes());
    dst[50..54].copy_from_slice(&0u32.to_le_bytes());
}

/// Crops a rectangular region directly from an in-memory 24-bit top-down BGR BMP buffer.
/// Returns `(bgr24_bytes, clamped_w, clamped_h, row_stride)`.
pub fn crop_bmp24_region(
    bmp: &[u8],
    full_w: u32,
    full_h: u32,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, u32, u32, usize), String> {
    if bmp.len() < BMP_HEADER_SIZE || full_w == 0 || full_h == 0 {
        return Err("Invalid capture buffer".to_string());
    }
    let sx = x.clamp(0, full_w.saturating_sub(1) as i32) as u32;
    let sy = y.clamp(0, full_h.saturating_sub(1) as i32) as u32;
    let cw = w.min(full_w.saturating_sub(sx));
    let ch = h.min(full_h.saturating_sub(sy));
    if cw == 0 || ch == 0 {
        return Err("Selection region is empty".to_string());
    }

    let src_stride = bmp24_stride(full_w);
    let expected_min = BMP_HEADER_SIZE + src_stride * (full_h as usize);
    if bmp.len() < expected_min {
        return Err("Truncated capture BMP buffer".to_string());
    }

    let pixels = &bmp[BMP_HEADER_SIZE..];
    let dst_stride = bmp24_stride(cw);
    let copy_row_bytes = (cw as usize) * 3;
    let mut out = vec![0u8; dst_stride * (ch as usize)];

    for row in 0..(ch as usize) {
        let src_off = ((sy as usize) + row) * src_stride + (sx as usize) * 3;
        let dst_off = row * dst_stride;
        out[dst_off..dst_off + copy_row_bytes]
            .copy_from_slice(&pixels[src_off..src_off + copy_row_bytes]);
    }

    Ok((out, cw, ch, dst_stride))
}

/// Crops a rectangular region from the capture BMP and encodes it to fast lossless PNG bytes.
#[cfg(test)]
pub fn crop_bmp24_to_png(
    bmp: &[u8],
    full_w: u32,
    full_h: u32,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
) -> Result<Vec<u8>, String> {
    let (bgr, cw, ch, stride) = crop_bmp24_region(bmp, full_w, full_h, x, y, w, h)?;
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
    encode_rgb24_to_png(&rgb, cw, ch)
}

pub fn get_virtual_screen_bounds() -> Option<(i32, i32, u32, u32)> {
    #[cfg(windows)]
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w > 0 && h > 0 {
            Some((x, y, w as u32, h as u32))
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Checks whether a physical screen point `(x, y)` lies inside any currently connected monitor.
pub fn is_point_on_any_monitor(x: i32, y: i32) -> bool {
    #[cfg(windows)]
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
        !hmon.is_invalid()
    }
    #[cfg(not(windows))]
    {
        let _ = (x, y);
        true
    }
}

pub fn capture_virtual_screen(
    mode: String,
    skip_hwnd: Option<isize>,
) -> Result<CaptureSession, String> {
    #[cfg(windows)]
    {
        capture_windows(mode, skip_hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = (mode, skip_hwnd);
        Err("PinTrans capture is only supported on Windows 10/11".to_string())
    }
}

#[cfg(windows)]
fn capture_windows(mode: String, skip_hwnd: Option<isize>) -> Result<CaptureSession, String> {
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

        // Use pure SRCCOPY (without CAPTUREBLT): on Windows 10/11 DWM already composites all
        // desktop layers into the screen DC, while CAPTUREBLT causes DWM stalls and cursor flicker.
        let blt_ok = BitBlt(
            hdc_mem,
            0,
            0,
            width,
            height,
            hdc_screen,
            origin_x,
            origin_y,
            SRCCOPY,
        );

        let stride = bmp24_stride(w);
        let pixel_data_len = stride * (h as usize);
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 24, // 24-bit BGR: 25% smaller, zero Rust pixel-swap loop, guaranteed opaque
                biCompression: BI_RGB.0,
                biSizeImage: pixel_data_len as u32,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default(); 1],
        };

        let mut bmp = Vec::with_capacity(BMP_HEADER_SIZE + pixel_data_len);
        // SAFETY: header bytes are initialized immediately below and GetDIBits writes all pixel bytes.
        bmp.resize(BMP_HEADER_SIZE, 0);
        write_bmp24_header(&mut bmp, w, h, pixel_data_len);
        bmp.set_len(BMP_HEADER_SIZE + pixel_data_len);

        let lines = GetDIBits(
            hdc_mem,
            hbm,
            0,
            h,
            Some(bmp.as_mut_ptr().add(BMP_HEADER_SIZE) as *mut _),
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

        let monitors = enumerate_monitors(origin_x, origin_y);
        let primary_scale = monitors
            .iter()
            .find(|m| m.is_primary)
            .map(|m| m.scale_factor)
            .unwrap_or(1.0);
        let mut cursor_pt = POINT { x: origin_x, y: origin_y };
        let _ = GetCursorPos(&mut cursor_pt);
        let cursor_x = (cursor_pt.x - origin_x).clamp(0, width.saturating_sub(1));
        let cursor_y = (cursor_pt.y - origin_y).clamp(0, height.saturating_sub(1));
        let windows = enumerate_visible_windows(origin_x, origin_y, width, height, skip_hwnd);

        Ok(CaptureSession {
            meta: CaptureMetadata {
                session_id: Uuid::new_v4().to_string(),
                mode,
                width: w,
                height: h,
                origin_x,
                origin_y,
                primary_scale,
                cursor_x,
                cursor_y,
                monitors,
                windows,
            },
            bmp_bytes: bmp,
            revealed: false,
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
    skip_hwnd: Option<isize>,
) -> Vec<DetectedWindow> {
    struct WinCtx {
        origin_x: i32,
        origin_y: i32,
        screen_w: i32,
        screen_h: i32,
        skip_hwnd: Option<isize>,
        list: Vec<DetectedWindow>,
    }

    struct ChildCtx {
        origin_x: i32,
        origin_y: i32,
        parent_l: i32,
        parent_t: i32,
        parent_r: i32,
        parent_b: i32,
        parent_w: i32,
        parent_h: i32,
        parent_title: String,
        list: Vec<DetectedWindow>,
    }

    unsafe extern "system" fn child_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut ChildCtx);
        if ctx.list.len() >= 48 || !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }

        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return BOOL(1);
        }

        let left = (rect.left - ctx.origin_x).clamp(ctx.parent_l, ctx.parent_r);
        let top = (rect.top - ctx.origin_y).clamp(ctx.parent_t, ctx.parent_b);
        let right = (rect.right - ctx.origin_x).clamp(ctx.parent_l, ctx.parent_r);
        let bottom = (rect.bottom - ctx.origin_y).clamp(ctx.parent_t, ctx.parent_b);
        let w = right - left;
        let h = bottom - top;

        // Skip tiny controls or child rects nearly identical to the parent frame
        if w < 32 || h < 32 {
            return BOOL(1);
        }
        if w >= ctx.parent_w.saturating_sub(8) && h >= ctx.parent_h.saturating_sub(8) {
            return BOOL(1);
        }

        // Deduplicate overlapping child bounds with identical geometry
        if ctx.list.iter().any(|c| {
            (c.x - left).abs() <= 2
                && (c.y - top).abs() <= 2
                && (c.width as i32 - w).abs() <= 2
                && (c.height as i32 - h).abs() <= 2
        }) {
            return BOOL(1);
        }

        let title_len = GetWindowTextLengthW(hwnd);
        let raw_title = if title_len > 0 {
            let mut buf = vec![0u16; (title_len + 1) as usize];
            let got = GetWindowTextW(hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..got as usize])
                .trim()
                .to_string()
        } else {
            String::new()
        };
        let title = if !raw_title.is_empty() {
            raw_title
        } else {
            ctx.parent_title.clone()
        };

        ctx.list.push(DetectedWindow {
            hwnd: hwnd.0 as isize,
            title,
            x: left,
            y: top,
            width: w as u32,
            height: h as u32,
            children: Vec::new(),
        });

        BOOL(1)
    }

    unsafe extern "system" fn win_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut WinCtx);

        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }

        // Skip ONLY the capture overlay itself (allow detecting PinTrans Settings & active Pin windows)
        if ctx.skip_hwnd == Some(hwnd.0 as isize) {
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

        // Filter click-through overlays, invisible alpha=0 layered windows, and non-activating floating IME bars
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TRANSPARENT.0) != 0 {
            return BOOL(1);
        }
        if (ex_style & WS_EX_LAYERED.0) != 0 {
            let mut cr_key = COLORREF(0);
            let mut alpha = 255u8;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if GetLayeredWindowAttributes(
                hwnd,
                Some(&mut cr_key),
                Some(&mut alpha),
                Some(&mut flags),
            )
            .is_ok()
                && (flags.0 & LWA_ALPHA.0) != 0
                && alpha == 0
            {
                return BOOL(1);
            }
        }
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_NOACTIVATE.0) != 0 {
            return BOOL(1);
        }

        // Skip desktop wallpaper/backdrop shell classes (keep Shell_TrayWnd taskbar detectable!)
        let mut class_buf = [0u16; 64];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        let class_name = if class_len > 0 {
            String::from_utf16_lossy(&class_buf[..class_len as usize])
        } else {
            String::new()
        };
        if matches!(
            class_name.as_str(),
            "Progman"
                | "WorkerW"
                | "Windows.UI.Core.CoreWindow"
                | "EdgeUiInputTopWndClass"
                | "Shell_Dim"
                | "ThumbnailDeviceHelperWnd"
        ) {
            return BOOL(1);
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

        if w < 36 || h < 36 {
            return BOOL(1);
        }

        let title_len = GetWindowTextLengthW(hwnd);
        let raw_title = if title_len > 0 {
            let mut buf = vec![0u16; (title_len + 1) as usize];
            let got = GetWindowTextW(hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..got as usize])
                .trim()
                .to_string()
        } else {
            String::new()
        };

        let title = if !raw_title.is_empty() {
            raw_title
        } else if class_name == "Shell_TrayWnd" || class_name == "Shell_SecondaryTrayWnd" {
            "任务栏".to_string()
        } else if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            // Skip untitled tool/helper windows
            return BOOL(1);
        } else if !class_name.is_empty() {
            class_name.clone()
        } else {
            return BOOL(1);
        };

        let mut child_ctx = ChildCtx {
            origin_x: ctx.origin_x,
            origin_y: ctx.origin_y,
            parent_l: left,
            parent_t: top,
            parent_r: right,
            parent_b: bottom,
            parent_w: w,
            parent_h: h,
            parent_title: title.clone(),
            list: Vec::new(),
        };
        let _ = EnumChildWindows(
            hwnd,
            Some(child_cb),
            LPARAM(&mut child_ctx as *mut _ as isize),
        );

        ctx.list.push(DetectedWindow {
            hwnd: hwnd.0 as isize,
            title,
            x: left,
            y: top,
            width: w as u32,
            height: h as u32,
            children: child_ctx.list,
        });

        BOOL(1)
    }

    let mut ctx = WinCtx {
        origin_x,
        origin_y,
        screen_w,
        screen_h,
        skip_hwnd,
        list: Vec::new(),
    };

    unsafe {
        let _ = EnumWindows(Some(win_cb), LPARAM(&mut ctx as *mut _ as isize));
    }

    ctx.list
}
