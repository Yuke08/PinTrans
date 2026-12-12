use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeChatOcrStatus {
    pub detected: bool,
    pub version: Option<String>,
    pub ocr_path: Option<String>,
    pub mmmojo_path: Option<String>,
    pub note: String,
}

/// Scans standard Windows install paths for locally installed PC WeChat 3.x or 4.x OCR runtimes.
/// Strictly NEVER bundles any closed-source WeChat binaries.
pub fn detect_local_wechat_ocr() -> WeChatOcrStatus {
    // 1. Check WeChat 4.x (Weixin): wxocr.dll + mmmojo_64.dll
    let v4_roots = [
        PathBuf::from(r"C:\Program Files\Tencent\Weixin"),
        PathBuf::from(r"D:\Program Files\Tencent\Weixin"),
        PathBuf::from(r"C:\Program Files (x86)\Tencent\Weixin"),
    ];

    for root in &v4_roots {
        if let Some((ver, ocr_p, mm_p)) = scan_wechat_v4_dir(root) {
            return WeChatOcrStatus {
                detected: true,
                version: Some(format!("WeChat 4.x ({ver})")),
                ocr_path: Some(ocr_p.to_string_lossy().to_string()),
                mmmojo_path: Some(mm_p.to_string_lossy().to_string()),
                note: "已探测到本机微信 4.x OCR 组件；运行异常时将自动无感降级回内置 PaddleOCR"
                    .to_string(),
            };
        }
    }

    // 2. Check WeChat 3.x: %APPDATA%\Tencent\WeChat\XPlugin\Plugins\WeChatOCR\*\extracted\WeChatOCR.exe
    let v3_ocr = std::env::var_os("APPDATA").and_then(|appdata| {
        let plugin_root = PathBuf::from(appdata)
            .join("Tencent")
            .join("WeChat")
            .join("XPlugin")
            .join("Plugins")
            .join("WeChatOCR");
        find_latest_file(&plugin_root, "WeChatOCR.exe")
    });

    let v3_mmmojo = [
        PathBuf::from(r"C:\Program Files\Tencent\WeChat"),
        PathBuf::from(r"C:\Program Files (x86)\Tencent\WeChat"),
        PathBuf::from(r"D:\Program Files\Tencent\WeChat"),
    ]
    .iter()
    .find_map(|dir| find_latest_file(dir, "mmmojo.dll"));

    if let (Some(ocr_p), Some(mm_p)) = (v3_ocr, v3_mmmojo) {
        return WeChatOcrStatus {
            detected: true,
            version: Some("WeChat 3.x".to_string()),
            ocr_path: Some(ocr_p.to_string_lossy().to_string()),
            mmmojo_path: Some(mm_p.to_string_lossy().to_string()),
            note: "已探测到本机微信 3.x OCR 组件；运行异常时将自动无感降级回内置 PaddleOCR"
                .to_string(),
        };
    }

    WeChatOcrStatus {
        detected: false,
        version: None,
        ocr_path: None,
        mmmojo_path: None,
        note: "未检测到本机 PC 微信 OCR 组件，已自动使用内置离线 PaddleOCR (ch_PP-OCRv4)".to_string(),
    }
}

fn scan_wechat_v4_dir(root: &Path) -> Option<(String, PathBuf, PathBuf)> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.reverse();

    for dir in dirs {
        let mm = dir.join("mmmojo_64.dll");
        let ocr = dir.join("wxocr.dll");
        if mm.exists() && ocr.exists() {
            let ver = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "4.x".to_string());
            return Some((ver, ocr, mm));
        }
    }
    None
}

fn find_latest_file(root: &Path, filename: &str) -> Option<PathBuf> {
    if !root.exists() {
        return None;
    }
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut found = Vec::new();

    while let Some((dir, depth)) = stack.pop() {
        if depth > 4 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file() {
                if p.file_name()
                    .map(|n| n.to_string_lossy().eq_ignore_ascii_case(filename))
                    .unwrap_or(false)
                {
                    found.push(p);
                }
            } else if p.is_dir() {
                stack.push((p, depth + 1));
            }
        }
    }

    found.sort();
    found.pop()
}
