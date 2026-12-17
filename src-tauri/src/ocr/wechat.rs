use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[cfg(windows)]
use windows::{
    core::PCWSTR,
    Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
        KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
    },
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeChatOcrStatus {
    pub detected: bool,
    pub version: Option<String>,
    pub ocr_path: Option<String>,
    pub mmmojo_path: Option<String>,
    pub note: String,
}

/// Scans Windows Registry install paths, standard directories, and `%APPDATA%` XPlugin caches
/// for locally installed PC WeChat 4.x (`Weixin`) or 3.x (`WeChat`) OCR runtimes.
/// Strictly NEVER bundles any closed-source WeChat binaries.
pub fn detect_local_wechat_ocr() -> WeChatOcrStatus {
    let v4_roots = collect_wechat_v4_roots();
    let v4_xplugin_ocr = find_wechat_v4_xplugin_ocr();
    let mut v4_install_without_plugin: Option<(String, PathBuf)> = None;

    // 1. Check WeChat 4.x (Weixin): mmmojo_64.dll in <Weixin>\<ver>\ + wxocr.dll either
    //    co-located in <Weixin>\<ver>\ or extracted under %APPDATA%\Tencent\xwechat\xplugin\Plugins\WeChatOcr\*\extracted\wxocr.dll
    for root in &v4_roots {
        if let Some((ver, mm_p, local_ocr)) = scan_wechat_v4_dir(root) {
            if let Some(ocr_p) = local_ocr.or_else(|| v4_xplugin_ocr.clone()) {
                return WeChatOcrStatus {
                    detected: true,
                    version: Some(format!("WeChat 4.x ({ver})")),
                    ocr_path: Some(ocr_p.to_string_lossy().to_string()),
                    mmmojo_path: Some(mm_p.to_string_lossy().to_string()),
                    note: "已探测到本机微信 4.x OCR 组件（当前版本运行桥暂未启用，实际识别将自动降级为内置 PaddleOCR）"
                        .to_string(),
                };
            }
            if v4_install_without_plugin.is_none() {
                v4_install_without_plugin = Some((ver, mm_p));
            }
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

    let v3_roots = collect_wechat_v3_roots();
    let v3_mmmojo = v3_roots
        .iter()
        .find_map(|dir| find_latest_file(dir, "mmmojo.dll").or_else(|| find_latest_file(dir, "mmmojo_64.dll")));

    if let (Some(ocr_p), Some(mm_p)) = (v3_ocr, v3_mmmojo) {
        return WeChatOcrStatus {
            detected: true,
            version: Some("WeChat 3.x".to_string()),
            ocr_path: Some(ocr_p.to_string_lossy().to_string()),
            mmmojo_path: Some(mm_p.to_string_lossy().to_string()),
            note: "已探测到本机微信 3.x OCR 组件（当前版本运行桥暂未启用，实际识别将自动降级为内置 PaddleOCR）"
                .to_string(),
        };
    }

    if let Some((ver, mm_p)) = v4_install_without_plugin {
        return WeChatOcrStatus {
            detected: false,
            version: Some(format!("WeChat 4.x ({ver})")),
            ocr_path: None,
            mmmojo_path: Some(mm_p.to_string_lossy().to_string()),
            note: "已检测到本机微信 4.x，但尚未发现 wxocr.dll 插件（请先在微信内使用一次截图「提取文字」触发微信自动下载 OCR 插件，再点击重新探测）；当前自动使用内置 PaddleOCR"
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

fn find_wechat_v4_xplugin_ocr() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let candidates = [
        PathBuf::from(&appdata)
            .join("Tencent")
            .join("xwechat")
            .join("xplugin")
            .join("Plugins")
            .join("WeChatOcr"),
        PathBuf::from(&appdata)
            .join("Tencent")
            .join("Weixin")
            .join("xplugin")
            .join("Plugins")
            .join("WeChatOcr"),
    ];
    candidates
        .iter()
        .find_map(|root| find_latest_file(root, "wxocr.dll"))
}

fn collect_wechat_v4_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    #[cfg(windows)]
    {
        let reg_queries: &[(HKEY, &str, &str)] = &[
            (HKEY_CURRENT_USER, r"Software\Tencent\Weixin", "InstallPath"),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\Weixin",
                "InstallLocation",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Weixin",
                "InstallLocation",
            ),
            (
                HKEY_CURRENT_USER,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Weixin",
                "InstallLocation",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\Weixin",
                "DisplayIcon",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Weixin",
                "DisplayIcon",
            ),
            (
                HKEY_CURRENT_USER,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Weixin",
                "DisplayIcon",
            ),
        ];
        for &(hive, subkey, val_name) in reg_queries {
            if let Some(raw) = read_reg_string(hive, subkey, val_name) {
                if let Some(dir) = normalize_install_root(&raw) {
                    push_unique_dir(&mut roots, &mut seen, dir);
                }
            }
        }
    }

    for fallback in [
        r"C:\Program Files\Tencent\Weixin",
        r"D:\Program Files\Tencent\Weixin",
        r"C:\Program Files (x86)\Tencent\Weixin",
        r"D:\Program Files (x86)\Tencent\Weixin",
    ] {
        push_unique_dir(&mut roots, &mut seen, PathBuf::from(fallback));
    }

    roots
}

fn collect_wechat_v3_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();

    #[cfg(windows)]
    {
        let reg_queries: &[(HKEY, &str, &str)] = &[
            (HKEY_CURRENT_USER, r"Software\Tencent\WeChat", "InstallPath"),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\WeChat",
                "InstallLocation",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\WeChat",
                "InstallLocation",
            ),
            (
                HKEY_CURRENT_USER,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\WeChat",
                "InstallLocation",
            ),
            (
                HKEY_LOCAL_MACHINE,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\WeChat",
                "DisplayIcon",
            ),
        ];
        for &(hive, subkey, val_name) in reg_queries {
            if let Some(raw) = read_reg_string(hive, subkey, val_name) {
                if let Some(dir) = normalize_install_root(&raw) {
                    push_unique_dir(&mut roots, &mut seen, dir);
                }
            }
        }
    }

    for fallback in [
        r"C:\Program Files\Tencent\WeChat",
        r"C:\Program Files (x86)\Tencent\WeChat",
        r"D:\Program Files\Tencent\WeChat",
        r"D:\Program Files (x86)\Tencent\WeChat",
    ] {
        push_unique_dir(&mut roots, &mut seen, PathBuf::from(fallback));
    }

    roots
}

fn push_unique_dir(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, dir: PathBuf) {
    let key = dir.to_string_lossy().to_ascii_lowercase();
    if seen.insert(key) {
        out.push(dir);
    }
}

/// Cleans Windows registry path values such as `"D:\软件\Weixin"` or `"D:\软件\Weixin\Weixin.exe",0`
/// into an install root directory.
pub(crate) fn normalize_install_root(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_icon_idx = match trimmed.rfind(',') {
        Some(idx) if trimmed[idx + 1..].trim().chars().all(|c| c.is_ascii_digit() || c == '-') => {
            &trimmed[..idx]
        }
        _ => trimmed,
    };
    let cleaned = without_icon_idx.trim().trim_matches('"').trim();
    if cleaned.is_empty() {
        return None;
    }
    let path = PathBuf::from(cleaned);
    let lower = cleaned.to_ascii_lowercase();
    if lower.ends_with(".exe") || lower.ends_with(".dll") {
        path.parent().map(|p| p.to_path_buf())
    } else {
        Some(path)
    }
}

#[cfg(windows)]
fn read_reg_string(hive: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();

    for access in [
        KEY_READ,
        KEY_READ | KEY_WOW64_64KEY,
        KEY_READ | KEY_WOW64_32KEY,
    ] {
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(hive, PCWSTR(subkey_w.as_ptr()), 0, access, &mut hkey).is_err() {
                continue;
            }
            let mut value_type = REG_VALUE_TYPE::default();
            let mut byte_len: u32 = 0;
            let res = RegQueryValueExW(
                hkey,
                PCWSTR(value_w.as_ptr()),
                None,
                Some(&mut value_type),
                None,
                Some(&mut byte_len),
            );
            if res.is_ok()
                && byte_len >= 2
                && (value_type == REG_SZ || value_type == REG_EXPAND_SZ)
            {
                let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
                let mut read_len = (buf.len() * 2) as u32;
                let ok = RegQueryValueExW(
                    hkey,
                    PCWSTR(value_w.as_ptr()),
                    None,
                    Some(&mut value_type),
                    Some(buf.as_mut_ptr() as *mut u8),
                    Some(&mut read_len),
                )
                .is_ok();
                let _ = RegCloseKey(hkey);
                if ok {
                    let u16_len = (read_len as usize / 2).min(buf.len());
                    let slice = &buf[..u16_len];
                    let trimmed_len = slice
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(slice.len());
                    let s = String::from_utf16_lossy(&slice[..trimmed_len]);
                    if !s.trim().is_empty() {
                        return Some(s);
                    }
                }
            } else {
                let _ = RegCloseKey(hkey);
            }
        }
    }
    None
}

/// Scans a WeChat 4.x (`Weixin`) root directory for the newest version subdirectory containing
/// `mmmojo_64.dll` (and optionally a co-located `wxocr.dll`).
pub(crate) fn scan_wechat_v4_dir(root: &Path) -> Option<(String, PathBuf, Option<PathBuf>)> {
    if !root.exists() {
        return None;
    }

    // Handle the case where root itself directly contains mmmojo_64.dll
    let direct_mm = root.join("mmmojo_64.dll");
    if direct_mm.exists() {
        let local_ocr = root.join("wxocr.dll");
        let ver = root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "4.x".to_string());
        return Some((ver, direct_mm, local_ocr.exists().then_some(local_ocr)));
    }

    let entries = std::fs::read_dir(root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort_by(|a, b| compare_version_paths(a, b));
    dirs.reverse();

    for dir in dirs {
        let mm = dir.join("mmmojo_64.dll");
        if mm.exists() {
            let ocr = dir.join("wxocr.dll");
            let ver = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "4.x".to_string());
            return Some((ver, mm, ocr.exists().then_some(ocr)));
        }
    }
    None
}

fn parse_version_segments(name: &str) -> Vec<u32> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u32>().ok())
        .collect()
}

pub(crate) fn compare_version_paths(a: &Path, b: &Path) -> Ordering {
    let a_name = a.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let b_name = b.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let a_segs = parse_version_segments(&a_name);
    let b_segs = parse_version_segments(&b_name);
    if !a_segs.is_empty() && !b_segs.is_empty() {
        let ord = a_segs.cmp(&b_segs);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.cmp(b)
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

    found.sort_by(|a, b| {
        let a_parent = a.parent().and_then(|p| p.parent()).unwrap_or(a);
        let b_parent = b.parent().and_then(|p| p.parent()).unwrap_or(b);
        compare_version_paths(a_parent, b_parent).then_with(|| a.cmp(b))
    });
    found.pop()
}
