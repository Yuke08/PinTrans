use crate::state::{
    CaptureMetadata, CapturePixels, CaptureSession, DetectedWindow, MonitorInfo,
};
#[cfg(windows)]
use crate::state::SharedCaptureBuffer;
#[cfg(test)]
use crate::system::{bgra32_to_rgb24, encode_rgb24_to_png};
#[cfg(windows)]
use parking_lot::Mutex;
#[cfg(windows)]
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

#[cfg(windows)]
use windows::{
    core::Interface,
    Win32::{
        Foundation::{BOOL, COLORREF, HWND, LPARAM, POINT, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
                D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_STAGING,
            },
            Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_SAMPLE_DESC},
                CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
                DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
            },
            Gdi::{
                BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject,
                EnumDisplayMonitors, GetDC, GetMonitorInfoW, MonitorFromPoint, ReleaseDC,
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
                EnumChildWindows, EnumWindows, GetClassNameW, GetCursorPos,
                GetLayeredWindowAttributes, GetSystemMetrics, GetWindowLongW, GetWindowRect,
                GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindowVisible, GWL_EXSTYLE,
                LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, MONITORINFOF_PRIMARY,
                SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
                WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
            },
        },
    },
};

pub const BMP_HEADER_SIZE: usize = 54;

/// Writes a standard 54-byte 32-bit top-down BGRA BMP header into `dst[..54]`.
fn write_bmp32_header(dst: &mut [u8], width: u32, height: u32, pixel_data_len: usize) {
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
    dst[28..30].copy_from_slice(&32u16.to_le_bytes()); // 32-bit BGRA
    dst[30..34].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dst[34..38].copy_from_slice(&(pixel_data_len as u32).to_le_bytes());
    dst[38..42].copy_from_slice(&0i32.to_le_bytes());
    dst[42..46].copy_from_slice(&0i32.to_le_bytes());
    dst[46..50].copy_from_slice(&0u32.to_le_bytes());
    dst[50..54].copy_from_slice(&0u32.to_le_bytes());
}

/// Builds a 32-bit top-down BMP file from tightly-packed BGRA32 pixels (used only for fallback protocol).
pub fn build_bmp32_from_bgra(bgra: &[u8], width: u32, height: u32) -> Vec<u8> {
    let pixel_len = (width as usize) * (height as usize) * 4;
    let copy_len = pixel_len.min(bgra.len());
    let mut out = vec![0u8; BMP_HEADER_SIZE + pixel_len];
    write_bmp32_header(&mut out, width, height, pixel_len);
    out[BMP_HEADER_SIZE..BMP_HEADER_SIZE + copy_len].copy_from_slice(&bgra[..copy_len]);
    for px in out[BMP_HEADER_SIZE..BMP_HEADER_SIZE + copy_len].chunks_exact_mut(4) {
        px[3] = 255;
    }
    out
}

/// Crops a rectangular region directly from a tightly-packed top-down 32-bit BGRA pixel buffer.
/// Returns `(bgra32_bytes, clamped_w, clamped_h)`.
pub fn crop_bgra32_region(
    bgra: &[u8],
    full_w: u32,
    full_h: u32,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    if full_w == 0 || full_h == 0 {
        return Err("Invalid capture buffer".to_string());
    }
    let sx = x.clamp(0, full_w.saturating_sub(1) as i32) as u32;
    let sy = y.clamp(0, full_h.saturating_sub(1) as i32) as u32;
    let cw = w.min(full_w.saturating_sub(sx));
    let ch = h.min(full_h.saturating_sub(sy));
    if cw == 0 || ch == 0 {
        return Err("Selection region is empty".to_string());
    }

    let src_stride = (full_w as usize) * 4;
    let expected_min = src_stride * (full_h as usize);
    if bgra.len() < expected_min {
        return Err("Truncated capture BGRA buffer".to_string());
    }

    let dst_stride = (cw as usize) * 4;
    let mut out = vec![0u8; dst_stride * (ch as usize)];

    for row in 0..(ch as usize) {
        let src_off = ((sy as usize) + row) * src_stride + (sx as usize) * 4;
        let dst_off = row * dst_stride;
        out[dst_off..dst_off + dst_stride]
            .copy_from_slice(&bgra[src_off..src_off + dst_stride]);
    }

    Ok((out, cw, ch))
}

/// Crops a rectangular region from a BGRA32 buffer and encodes it to fast lossless PNG bytes.
#[cfg(test)]
pub fn crop_bgra32_to_png(
    bgra: &[u8],
    full_w: u32,
    full_h: u32,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
) -> Result<Vec<u8>, String> {
    let (cropped, cw, ch) = crop_bgra32_region(bgra, full_w, full_h, x, y, w, h)?;
    let rgb = bgra32_to_rgb24(&cropped, cw, ch);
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

#[cfg(windows)]
struct DxgiOutputState {
    desktop_rect: RECT,
    width: u32,
    height: u32,
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    has_frame: bool,
}

#[cfg(windows)]
struct DxgiCapturer {
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    outputs: Vec<DxgiOutputState>,
}

// SAFETY: DxgiCapturer is only ever accessed exclusively behind a Mutex.
#[cfg(windows)]
unsafe impl Send for DxgiCapturer {}

#[cfg(windows)]
static DXGI_CAPTURER: OnceLock<Mutex<Option<DxgiCapturer>>> = OnceLock::new();

#[cfg(windows)]
impl DxgiCapturer {
    fn new() -> Result<Self, String> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let origin_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let origin_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if width <= 0 || height <= 0 {
                return Err("Invalid virtual screen bounds".to_string());
            }
            let v_w = width as u32;
            let v_h = height as u32;

            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?;

            let mut outputs = Vec::new();
            let mut adapter_idx = 0u32;
            loop {
                let adapter = match factory.EnumAdapters1(adapter_idx) {
                    Ok(a) => a,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(format!("EnumAdapters1 failed: {e}")),
                };
                adapter_idx += 1;

                // Collect attached outputs on this adapter first so we only create a D3D11 device if needed
                let mut attached = Vec::new();
                let mut out_idx = 0u32;
                loop {
                    let output = match adapter.EnumOutputs(out_idx) {
                        Ok(o) => o,
                        Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                        Err(_) => break,
                    };
                    out_idx += 1;
                    if let Ok(desc) = output.GetDesc() {
                        if desc.AttachedToDesktop.as_bool() {
                            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                                return Err("Rotated monitor detected; using GDI fallback".to_string());
                            }
                            attached.push((output, desc.DesktopCoordinates));
                        }
                    }
                }

                if attached.is_empty() {
                    continue;
                }

                let mut device_opt: Option<ID3D11Device> = None;
                let mut context_opt: Option<ID3D11DeviceContext> = None;
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device_opt),
                    None,
                    Some(&mut context_opt),
                )
                .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
                let device = device_opt.ok_or_else(|| "D3D11CreateDevice returned None".to_string())?;
                let context =
                    context_opt.ok_or_else(|| "D3D11CreateDevice returned no context".to_string())?;

                for (output, rect) in attached {
                    let output1: IDXGIOutput1 = output
                        .cast()
                        .map_err(|e| format!("Cast IDXGIOutput1 failed: {e}"))?;
                    let dupl = output1
                        .DuplicateOutput(&device)
                        .map_err(|e| format!("DuplicateOutput failed: {e}"))?;
                    let dupl_desc = dupl.GetDesc();
                    if dupl_desc.ModeDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                        return Err(format!(
                            "Non-BGRA8 DXGI format ({:?}); using GDI fallback",
                            dupl_desc.ModeDesc.Format
                        ));
                    }
                    let ow = dupl_desc.ModeDesc.Width;
                    let oh = dupl_desc.ModeDesc.Height;
                    let rw = (rect.right - rect.left).max(0) as u32;
                    let rh = (rect.bottom - rect.top).max(0) as u32;
                    if ow == 0 || oh == 0 || ow != rw || oh != rh {
                        return Err("DXGI output dims mismatch desktop rect".to_string());
                    }

                    let staging_desc = D3D11_TEXTURE2D_DESC {
                        Width: ow,
                        Height: oh,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut staging_opt: Option<ID3D11Texture2D> = None;
                    device
                        .CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))
                        .map_err(|e| format!("CreateTexture2D staging failed: {e}"))?;
                    let staging =
                        staging_opt.ok_or_else(|| "CreateTexture2D returned None".to_string())?;

                    let mut out_state = DxgiOutputState {
                        desktop_rect: rect,
                        width: ow,
                        height: oh,
                        _device: device.clone(),
                        context: context.clone(),
                        dupl,
                        staging,
                        has_frame: false,
                    };

                    // Prime one desktop frame during background init so the very first F1 capture is instant
                    Self::prime_output(&mut out_state);
                    outputs.push(out_state);
                }
            }

            if outputs.is_empty() {
                return Err("No DXGI desktop outputs found".to_string());
            }

            Ok(Self {
                origin_x,
                origin_y,
                width: v_w,
                height: v_h,
                outputs,
            })
        }
    }

    unsafe fn prime_output(out: &mut DxgiOutputState) {
        for _ in 0..2 {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match out.dupl.AcquireNextFrame(60, &mut frame_info, &mut resource) {
                Ok(()) => {
                    if let Some(res) = resource {
                        if let Ok(tex) = res.cast::<ID3D11Texture2D>() {
                            out.context.CopyResource(&out.staging, &tex);
                            if frame_info.LastPresentTime != 0 || frame_info.AccumulatedFrames > 0 {
                                out.has_frame = true;
                            }
                        }
                    }
                    let _ = out.dupl.ReleaseFrame();
                    if out.has_frame {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    fn capture_into(
        &mut self,
        dst_bgra: &mut [u8],
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        if self.origin_x != origin_x
            || self.origin_y != origin_y
            || self.width != width
            || self.height != height
        {
            return Err("Virtual screen topology changed".to_string());
        }
        let full_stride = (width as usize) * 4;
        if dst_bgra.len() < full_stride * (height as usize) {
            return Err("Destination buffer too small".to_string());
        }

        let single_output = self.outputs.len() == 1;
        // For multi-monitor layouts with mismatched heights, clear uncovered bounding-box corners
        if !single_output {
            dst_bgra[..full_stride * (height as usize)].fill(0);
        }

        unsafe {
            for out in &mut self.outputs {
                // Drain/acquire latest composited desktop surface
                let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource = None;
                let timeout = if out.has_frame { 0 } else { 40 };
                match out.dupl.AcquireNextFrame(timeout, &mut frame_info, &mut resource) {
                    Ok(()) => {
                        if let Some(res) = resource {
                            let tex: ID3D11Texture2D = res
                                .cast()
                                .map_err(|e| format!("Cast DXGI frame texture failed: {e}"))?;
                            if frame_info.LastPresentTime != 0
                                || frame_info.AccumulatedFrames > 0
                                || out.has_frame
                            {
                                out.context.CopyResource(&out.staging, &tex);
                                out.has_frame = true;
                            }
                        }
                        let _ = out.dupl.ReleaseFrame();
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT && out.has_frame => {
                        // No desktop update since last acquired frame; staging texture is already current
                    }
                    Err(e) => {
                        return Err(format!("AcquireNextFrame failed: {e}"));
                    }
                }

                if !out.has_frame {
                    return Err("DXGI output had no presented frame yet".to_string());
                }

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                out.context
                    .Map(&out.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|e| format!("DXGI Map staging failed: {e}"))?;

                let dst_x = (out.desktop_rect.left - origin_x).max(0) as usize;
                let dst_y = (out.desktop_rect.top - origin_y).max(0) as usize;
                let copy_w = (out.width as usize).min((width as usize).saturating_sub(dst_x));
                let copy_h = (out.height as usize).min((height as usize).saturating_sub(dst_y));
                let copy_row_bytes = copy_w * 4;
                let pitch = mapped.RowPitch as usize;
                let src_base = mapped.pData as *const u8;

                if single_output
                    && dst_x == 0
                    && dst_y == 0
                    && copy_w == width as usize
                    && copy_h == height as usize
                    && pitch == full_stride
                {
                    std::ptr::copy_nonoverlapping(
                        src_base,
                        dst_bgra.as_mut_ptr(),
                        full_stride * copy_h,
                    );
                } else {
                    for row in 0..copy_h {
                        let dst_off = (dst_y + row) * full_stride + dst_x * 4;
                        std::ptr::copy_nonoverlapping(
                            src_base.add(row * pitch),
                            dst_bgra.as_mut_ptr().add(dst_off),
                            copy_row_bytes,
                        );
                    }
                }

                out.context.Unmap(&out.staging, 0);
            }
        }

        Ok(())
    }
}

/// Pre-initializes the persistent DXGI Desktop Duplication capturer in the background at startup.
pub fn prewarm_dxgi() {
    #[cfg(windows)]
    {
        let lock = DXGI_CAPTURER.get_or_init(|| Mutex::new(None));
        let mut guard = lock.lock();
        if guard.is_none() {
            if let Ok(cap) = DxgiCapturer::new() {
                *guard = Some(cap);
            }
        }
    }
}

#[cfg(windows)]
fn capture_gdi_dibsection_bgra32_into(
    dst_bgra: &mut [u8],
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let w = width as u32;
    let h = height as u32;
    let pixel_len = (w as usize) * (h as usize) * 4;
    if dst_bgra.len() < pixel_len {
        return Err("Destination buffer too small for GDI DIBSection".to_string());
    }

    unsafe {
        let hdc_screen = GetDC(HWND::default());
        if hdc_screen.is_invalid() {
            return Err("Failed to acquire screen DC".to_string());
        }

        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down 32-bit BGRA DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: pixel_len as u32,
                ..Default::default()
            },
            bmiColors: [Default::default(); 1],
        };

        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbm_res = CreateDIBSection(hdc_screen, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0);
        let hbm = match hbm_res {
            Ok(b) if !b.is_invalid() && !bits_ptr.is_null() => b,
            _ => {
                let _ = DeleteDC(hdc_mem);
                ReleaseDC(HWND::default(), hdc_screen);
                return Err("CreateDIBSection(32bpp) failed".to_string());
            }
        };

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
            SRCCOPY,
        );

        if blt_ok.is_ok() {
            std::ptr::copy_nonoverlapping(bits_ptr as *const u8, dst_bgra.as_mut_ptr(), pixel_len);
        }

        SelectObject(hdc_mem, old_obj);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(HWND::default(), hdc_screen);

        if blt_ok.is_err() {
            return Err("Win32 screen BitBlt failed".to_string());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn capture_pixels_fast_into(
    dst_bgra: &mut [u8],
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let w = width as u32;
    let h = height as u32;

    // Fast path: DXGI Desktop Duplication (~5ms on 3440x1440!)
    let lock = DXGI_CAPTURER.get_or_init(|| Mutex::new(None));
    let mut needs_async_reinit = false;
    {
        let mut guard = lock.lock();
        if let Some(ref mut dxgi) = *guard {
            if dxgi.capture_into(dst_bgra, origin_x, origin_y, w, h).is_ok() {
                return Ok(());
            }
            // Topology changed or DXGI_ERROR_ACCESS_LOST -> drop stale duplicator and re-init asynchronously
            *guard = None;
            needs_async_reinit = true;
        }
    }

    if needs_async_reinit {
        std::thread::spawn(|| {
            prewarm_dxgi();
        });
    }

    // Fallback: fast 32-bit CreateDIBSection + BitBlt (~37ms on 3440x1440)
    capture_gdi_dibsection_bgra32_into(dst_bgra, origin_x, origin_y, width, height)
}

#[cfg(any(test, not(windows)))]
pub fn capture_virtual_screen(
    mode: String,
    skip_hwnd: Option<isize>,
) -> Result<CaptureSession, String> {
    #[cfg(windows)]
    {
        capture_windows(mode, skip_hwnd, None)
    }
    #[cfg(not(windows))]
    {
        let _ = (mode, skip_hwnd);
        Err("PinTrans capture is only supported on Windows 10/11".to_string())
    }
}

#[cfg(windows)]
pub fn capture_virtual_screen_into(
    mode: String,
    skip_hwnd: Option<isize>,
    shared_buf: Option<Arc<SharedCaptureBuffer>>,
) -> Result<CaptureSession, String> {
    capture_windows(mode, skip_hwnd, shared_buf)
}

#[cfg(windows)]
fn capture_windows(
    mode: String,
    skip_hwnd: Option<isize>,
    shared_buf: Option<Arc<SharedCaptureBuffer>>,
) -> Result<CaptureSession, String> {
    unsafe {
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
        let byte_len = (w as usize) * (h as usize) * 4;

        let (pixels, shared_buffer_gen) = match shared_buf {
            Some(buf) if buf.capacity() >= byte_len => {
                let dst = buf.as_mut_slice(byte_len);
                capture_pixels_fast_into(dst, origin_x, origin_y, width, height)?;
                let gen = buf.generation;
                (CapturePixels::SharedBgra { buf, byte_len }, Some(gen))
            }
            _ => {
                let mut owned = Vec::<u8>::with_capacity(byte_len);
                owned.set_len(byte_len);
                capture_pixels_fast_into(&mut owned, origin_x, origin_y, width, height)?;
                (CapturePixels::OwnedBgra(owned), None)
            }
        };

        let monitors = enumerate_monitors(origin_x, origin_y);
        let primary_scale = monitors
            .iter()
            .find(|m| m.is_primary)
            .map(|m| m.scale_factor)
            .unwrap_or(1.0);
        let mut cursor_pt = POINT {
            x: origin_x,
            y: origin_y,
        };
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
                shared_buffer_gen,
                monitors,
                windows,
            },
            pixels,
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
