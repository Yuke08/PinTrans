use crate::ocr::OcrService;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutConfig {
    pub capture: String,
    pub capture_translate: String,
    pub capture_ocr: String,
}

impl Default for ShortcutConfig {
    fn default() -> Self {
        Self {
            capture: "F1".to_string(),
            capture_translate: "Alt+F1".to_string(),
            capture_ocr: "Ctrl+Shift+O".to_string(),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub theme: String,             // "system" | "light" | "dark"
    pub language: String,          // "zh-CN" | "en-US"
    pub autostart: bool,
    #[serde(default = "default_true")]
    pub auto_check_update: bool,
    pub smart_window_detect: bool,
    pub show_magnifier: bool,
    pub shortcuts: ShortcutConfig,
    pub ocr_engine: String,        // "paddle" | "wechat"
    pub translate_provider: String,// "free" | "llm" | "classic"
    pub llm_preset: String,        // "deepseek" | "openai" | "gemini" | "qwen" | "ollama"
    pub llm_base_url: String,
    pub llm_model: String,
    #[serde(default)]
    pub llm_system_prompt: String,
    pub classic_provider: String,  // "deepl" | "tencent" | "baidu" | "youdao"
    #[serde(default)]
    pub last_save_dir: Option<String>,
    #[serde(default)]
    pub settings_window_pos: Option<(i32, i32)>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            language: "zh-CN".to_string(),
            autostart: false,
            auto_check_update: true,
            smart_window_detect: true,
            show_magnifier: true,
            shortcuts: ShortcutConfig::default(),
            ocr_engine: "paddle".to_string(),
            translate_provider: "free".to_string(),
            llm_preset: "deepseek".to_string(),
            llm_base_url: "https://api.deepseek.com/v1".to_string(),
            llm_model: "deepseek-chat".to_string(),
            llm_system_prompt: String::new(),
            classic_provider: "deepl".to_string(),
            last_save_dir: None,
            settings_window_pos: None,
        }
    }
}

impl AppSettings {
    pub fn config_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("PinTrans").join("settings.json"))
    }

    pub fn load() -> Self {
        if let Some(path) = Self::config_path() {
            if let Ok(raw) = std::fs::read_to_string(path) {
                if let Ok(parsed) = serde_json::from_str::<Self>(&raw) {
                    return parsed;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = Self::config_path() else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let data = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, data).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorInfo {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedWindow {
    pub hwnd: isize,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub children: Vec<DetectedWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureMetadata {
    pub session_id: String,
    pub mode: String, // "normal" | "translate" | "ocr"
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub primary_scale: f64,
    #[serde(default)]
    pub cursor_x: i32,
    #[serde(default)]
    pub cursor_y: i32,
    #[serde(default)]
    pub shared_buffer_gen: Option<u64>,
    pub monitors: Vec<MonitorInfo>,
    pub windows: Vec<DetectedWindow>,
}

#[cfg(windows)]
pub struct SharedCaptureBuffer {
    shared_buf: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2SharedBuffer,
    ptr: *mut u8,
    capacity: usize,
    pub generation: u64,
}

#[cfg(windows)]
unsafe impl Send for SharedCaptureBuffer {}
#[cfg(windows)]
unsafe impl Sync for SharedCaptureBuffer {}

#[cfg(windows)]
impl SharedCaptureBuffer {
    pub unsafe fn new(
        shared_buf: webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2SharedBuffer,
        ptr: *mut u8,
        capacity: usize,
        generation: u64,
    ) -> Self {
        Self {
            shared_buf,
            ptr,
            capacity,
            generation,
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub fn as_slice(&self, len: usize) -> &[u8] {
        let clamped = len.min(self.capacity);
        unsafe { std::slice::from_raw_parts(self.ptr, clamped) }
    }

    /// SAFETY: Caller must guarantee no concurrent readers/writers (synchronized via capture flow).
    #[inline]
    pub unsafe fn as_mut_slice(&self, len: usize) -> &mut [u8] {
        let clamped = len.min(self.capacity);
        std::slice::from_raw_parts_mut(self.ptr, clamped)
    }
}

#[cfg(windows)]
impl Drop for SharedCaptureBuffer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.shared_buf.Close();
        }
    }
}

pub enum CapturePixels {
    /// Tightly-packed top-down 32-bit BGRA pixels (width * height * 4 bytes).
    OwnedBgra(Vec<u8>),
    /// Zero-copy WebView2 shared memory buffer holding top-down 32-bit BGRA pixels.
    #[cfg(windows)]
    SharedBgra {
        buf: Arc<SharedCaptureBuffer>,
        byte_len: usize,
    },
}

impl CapturePixels {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            CapturePixels::OwnedBgra(v) => v.as_slice(),
            #[cfg(windows)]
            CapturePixels::SharedBgra { buf, byte_len } => buf.as_slice(*byte_len),
        }
    }
}

pub struct CaptureSession {
    pub meta: CaptureMetadata,
    /// Tightly-packed top-down 32-bit BGRA pixel buffer (either zero-copy SharedBuffer or owned Vec).
    pub pixels: CapturePixels,
    /// Tracks whether the capture overlay has already been uncloaked/revealed for this session.
    pub revealed: bool,
}

impl CaptureSession {
    pub fn crop_region_bgra32(
        &self,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
    ) -> Result<(Vec<u8>, u32, u32), String> {
        crate::capture::crop_bgra32_region(
            self.pixels.as_slice(),
            self.meta.width,
            self.meta.height,
            x,
            y,
            w,
            h,
        )
    }

    pub fn build_bmp32_bytes(&self) -> Vec<u8> {
        crate::capture::build_bmp32_from_bgra(
            self.pixels.as_slice(),
            self.meta.width,
            self.meta.height,
        )
    }

    #[cfg(test)]
    pub fn crop_region_png(&self, x: i32, y: i32, w: u32, h: u32) -> Result<Vec<u8>, String> {
        crate::capture::crop_bgra32_to_png(
            self.pixels.as_slice(),
            self.meta.width,
            self.meta.height,
            x,
            y,
            w,
            h,
        )
    }

    #[cfg(test)]
    pub fn encode_png(&self) -> Result<Vec<u8>, String> {
        self.crop_region_png(0, 0, self.meta.width, self.meta.height)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinMeta {
    pub id: String,
    pub width: u32,
    pub height: u32,
    pub has_translated: bool,
}

pub struct PinData {
    pub id: String,
    pub window_label: String,
    pub phys_x: i32,
    pub phys_y: i32,
    pub width: u32,
    pub height: u32,
    pub original_png: Vec<u8>,
    pub translated_png: Option<Vec<u8>>,
    pub presented: bool,
    pub pending_dismiss_capture: bool,
}

pub struct AppState {
    pub capture: RwLock<Option<CaptureSession>>,
    pub capture_bounds: RwLock<Option<(i32, i32, u32, u32)>>,
    #[cfg(windows)]
    pub shared_capture_buf: RwLock<Option<Arc<SharedCaptureBuffer>>>,
    pub capture_prewarmed: AtomicBool,
    pub capturing: AtomicBool,
    pub pins: RwLock<HashMap<String, PinData>>,
    pub standby_pin_label: RwLock<Option<String>>,
    pub standby_pin_ready: AtomicBool,
    pub settings: RwLock<AppSettings>,
    pub shortcut_errors: RwLock<HashMap<String, String>>,
    pub latest_update: RwLock<Option<crate::updater::UpdateCheckResult>>,
    pub update_downloading: AtomicBool,
    pub tray_update_item: RwLock<Option<tauri::menu::MenuItem<tauri::Wry>>>,
    pub ocr: Arc<OcrService>,
    pub resource_dir: PathBuf,
    pub settings_last_pos: RwLock<Option<(i32, i32)>>,
}

impl AppState {
    pub fn new(resource_dir: PathBuf) -> Self {
        let loaded = AppSettings::load();
        let initial_pos = loaded.settings_window_pos;
        Self {
            capture: RwLock::new(None),
            capture_bounds: RwLock::new(None),
            #[cfg(windows)]
            shared_capture_buf: RwLock::new(None),
            capture_prewarmed: AtomicBool::new(false),
            capturing: AtomicBool::new(false),
            pins: RwLock::new(HashMap::new()),
            standby_pin_label: RwLock::new(None),
            standby_pin_ready: AtomicBool::new(false),
            settings: RwLock::new(loaded),
            shortcut_errors: RwLock::new(HashMap::new()),
            latest_update: RwLock::new(None),
            update_downloading: AtomicBool::new(false),
            tray_update_item: RwLock::new(None),
            ocr: Arc::new(OcrService::new(resource_dir.clone())),
            resource_dir,
            settings_last_pos: RwLock::new(initial_pos),
        }
    }
}
