use crate::layout::{
    cluster_lines_into_paragraphs, detect_primary_language, BBox, OcrLine, OcrResult,
};
use crate::ocr::wechat_pb::{decode_ocr_response, encode_ocr_request, WxOcrResponse};
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering as AtomicOrdering};
use std::sync::{mpsc, Condvar, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use uuid::Uuid;

#[cfg(windows)]
use windows::{
    core::{PCSTR, PCWSTR},
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::{
            LibraryLoader::{
                GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
            },
            Registry::{
                RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
                HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_EXPAND_SZ,
                REG_SZ, REG_VALUE_TYPE,
            },
        },
    },
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeChatOcrStatus {
    pub detected: bool,
    #[serde(default)]
    pub runnable: bool,
    #[serde(default)]
    pub source: Option<String>, // "standalone" | "bundled" | "local-v3" | "local-v4" | None
    pub version: Option<String>,
    pub ocr_path: Option<String>,
    pub mmmojo_path: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeChatOcrDownloadProgress {
    pub percent: u8,
    pub current_file: String,
    pub file_index: usize,
    pub total_files: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub status: String, // "downloading" | "verifying" | "done" | "error"
    pub error: Option<String>,
}

/// Exact STranslate / ZGGSONG/WeChatOcr x64 standalone `wco_data` file manifest (~58.0 MB on disk).
const WCO_DATA_FILES: &[(&str, u64)] = &[
    ("WeChatOCR.exe", 36_592_232),
    ("mmmojo_64.dll", 2_495_368),
    ("x64.config", 3),
    ("Model/FPOCRRecog.xnet", 9_578_175),
    ("Model/OCRDetFP32.xnet.nas", 1_604_697),
    ("Model/OCRParaDetV1.1.0.26.xnet", 2_834_840),
    ("Model/OCRRecogFP32V1.1.0.26.xnet", 7_642_697),
    ("Model/RecDict", 40_000),
    ("Model/sohu_simp.txt", 15_000),
];

const WCO_NUGET_URL: &str =
    "https://api.nuget.org/v3-flatcontainer/wechatocr/1.0.5/wechatocr.1.0.5.nupkg";
const WCO_RAW_BASE: &str =
    "https://raw.githubusercontent.com/ZGGSONG/WeChatOcr/main/src/WeChatOcr/wco_data";

static RUNTIME_OP_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct RuntimeOpGuard;
impl RuntimeOpGuard {
    fn acquire() -> Result<Self, String> {
        if RUNTIME_OP_IN_FLIGHT
            .compare_exchange(false, true, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
            .is_err()
        {
            return Err("WeChatOCR 运行时正在下载或卸载中，请稍候".to_string());
        }
        Ok(Self)
    }
}
impl Drop for RuntimeOpGuard {
    fn drop(&mut self) {
        RUNTIME_OP_IN_FLIGHT.store(false, AtomicOrdering::SeqCst);
    }
}

pub fn standalone_runtime_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("PinTrans").join("wechat-ocr"))
}

fn is_complete_wco_data_dir(dir: &Path) -> bool {
    if RUNTIME_OP_IN_FLIGHT.load(AtomicOrdering::SeqCst) || !dir.is_dir() {
        return false;
    }
    WCO_DATA_FILES.iter().all(|(rel, min_bytes)| {
        let p = dir.join(rel);
        p.is_file()
            && p.metadata()
                .map(|m| m.len() >= *min_bytes)
                .unwrap_or(false)
    })
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedWeChatRuntime {
    pub source: &'static str,
    pub version: String,
    pub exe_path: PathBuf,
    pub mmmojo_path: PathBuf,
    pub user_lib_dir: PathBuf,
}

fn find_bundled_wco_data_dir(resource_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(rd) = resource_dir {
        candidates.push(rd.join("resources").join("wco_data"));
        candidates.push(rd.join("wco_data"));
    }
    candidates.push(PathBuf::from("src-tauri").join("resources").join("wco_data"));
    candidates.push(PathBuf::from("resources").join("wco_data"));
    candidates.into_iter().find(|d| is_complete_wco_data_dir(d))
}

pub(crate) fn resolve_runnable_runtime(resource_dir: Option<&Path>) -> Option<ResolvedWeChatRuntime> {
    // 1. User-downloaded standalone STranslate-compatible wco_data runtime (%APPDATA%\PinTrans\wechat-ocr)
    if let Some(dir) = standalone_runtime_dir() {
        if is_complete_wco_data_dir(&dir) {
            return Some(ResolvedWeChatRuntime {
                source: "standalone",
                version: "WeChatOCR 独立运行时 (wco_data)".to_string(),
                exe_path: dir.join("WeChatOCR.exe"),
                mmmojo_path: dir.join("mmmojo_64.dll"),
                user_lib_dir: dir,
            });
        }
    }

    // 2. Bundled wco_data directory next to application resources (if manually supplied)
    if let Some(dir) = find_bundled_wco_data_dir(resource_dir) {
        return Some(ResolvedWeChatRuntime {
            source: "bundled",
            version: "WeChatOCR 内置运行时 (wco_data)".to_string(),
            exe_path: dir.join("WeChatOCR.exe"),
            mmmojo_path: dir.join("mmmojo_64.dll"),
            user_lib_dir: dir,
        });
    }

    // 3. Locally installed PC WeChat 3.x (WeChatOCR.exe + mmmojo_64.dll)
    let v3_ocr = std::env::var_os("APPDATA").and_then(|appdata| {
        let plugin_root = PathBuf::from(appdata)
            .join("Tencent")
            .join("WeChat")
            .join("XPlugin")
            .join("Plugins")
            .join("WeChatOCR");
        find_latest_file(&plugin_root, "WeChatOCR.exe")
    });
    if let Some(exe_path) = v3_ocr {
        let v3_roots = collect_wechat_v3_roots();
        if let Some(mm_p) = v3_roots
            .iter()
            .find_map(|dir| find_latest_file(dir, "mmmojo_64.dll"))
        {
            if let Some(lib_dir) = mm_p.parent() {
                return Some(ResolvedWeChatRuntime {
                    source: "local-v3",
                    version: "本机 WeChat 3.x".to_string(),
                    exe_path,
                    mmmojo_path: mm_p.clone(),
                    user_lib_dir: lib_dir.to_path_buf(),
                });
            }
        }
    }

    None
}

/// Detects available WeChatOCR runtimes:
/// 1. Standalone STranslate-compatible x64 runtime (`%APPDATA%\PinTrans\wechat-ocr\`)
/// 2. Bundled `wco_data/` if present
/// 3. Locally installed PC WeChat 3.x (`WeChatOCR.exe` + `mmmojo_64.dll`)
/// 4. Informational detection of local PC WeChat 4.x (recommends 1-click standalone runtime download)
pub fn detect_local_wechat_ocr(resource_dir: Option<&Path>) -> WeChatOcrStatus {
    if let Some(rt) = resolve_runnable_runtime(resource_dir) {
        let note = match rt.source {
            "standalone" => {
                "独立 WeChatOCR 运行时已就绪（与 STranslate 同款离线引擎，常驻复用无需重启进程）"
                    .to_string()
            }
            "bundled" => "内置 WeChatOCR 运行时已就绪（常驻复用模式）".to_string(),
            _ => "已检测到本机微信 3.x OCR 组件并可直接调用（异常时自动降级 PaddleOCR）".to_string(),
        };
        return WeChatOcrStatus {
            detected: true,
            runnable: true,
            source: Some(rt.source.to_string()),
            version: Some(rt.version),
            ocr_path: Some(rt.exe_path.to_string_lossy().to_string()),
            mmmojo_path: Some(rt.mmmojo_path.to_string_lossy().to_string()),
            note,
        };
    }

    // Check local WeChat 4.x purely to give a helpful status explanation
    let v4_roots = collect_wechat_v4_roots();
    let v4_xplugin_ocr = find_wechat_v4_xplugin_ocr();
    for root in &v4_roots {
        if let Some((ver, mm_p, local_ocr)) = scan_wechat_v4_dir(root) {
            let ocr_p = local_ocr.or_else(|| v4_xplugin_ocr.clone());
            return WeChatOcrStatus {
                detected: false,
                runnable: false,
                source: Some("local-v4".to_string()),
                version: Some(format!("WeChat 4.x ({ver})")),
                ocr_path: ocr_p.map(|p| p.to_string_lossy().to_string()),
                mmmojo_path: Some(mm_p.to_string_lossy().to_string()),
                note: "本机微信为 4.x 架构，建议点击右侧「下载独立运行时 (58 MB)」获取与 STranslate 同款免依赖 WeChatOCR 引擎；未安装前自动使用内置 PaddleOCR"
                    .to_string(),
            };
        }
    }

    WeChatOcrStatus {
        detected: false,
        runnable: false,
        source: None,
        version: None,
        ocr_path: None,
        mmmojo_path: None,
        note: "尚未安装 WeChatOCR 独立运行时（约 58 MB，下载后免装微信即可离线使用）；未安装前自动使用内置 PaddleOCR"
            .to_string(),
    }
}

/// Safely replaces `dst` with `part`.
/// If `dst` is currently locked in-process (e.g., `mmmojo_64.dll` mapped from earlier OCR in the
/// same session) and already contains identical bytes, removes `part` and succeeds cleanly.
fn replace_file_or_keep_identical(part: &Path, dst: &Path) -> Result<(), String> {
    if dst.exists() && std::fs::remove_file(dst).is_err() {
        let part_bytes = std::fs::read(part).map_err(|e| format!("读取临时文件失败: {e}"))?;
        let dst_bytes = std::fs::read(dst).map_err(|e| format!("目标文件被占用且无法校验: {e}"))?;
        if part_bytes == dst_bytes {
            let _ = std::fs::remove_file(part);
            return Ok(());
        }
        let _ = std::fs::remove_file(part);
        return Err(format!(
            "文件 {} 正被当前进程占用，请重启 PinTrans 后重试",
            dst.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        ));
    }

    if let Err(err) = std::fs::rename(part, dst) {
        let _ = std::fs::remove_file(part);
        return Err(format!("保存 {} 失败: {err}", dst.display()));
    }
    Ok(())
}

/// Downloads the STranslate-compatible x64 `wco_data` runtime into `%APPDATA%\PinTrans\wechat-ocr\`.
/// Uses Microsoft NuGet Azure CDN (`api.nuget.org`, ~10 MB/s direct) as primary fast source and
/// extracts only the 9 x64 `content/wco_data/*` files (~58 MB on disk), falling back to GitHub raw.
pub async fn download_standalone_runtime(
    app: &AppHandle,
    mirror: &str,
    resource_dir: Option<&Path>,
) -> Result<WeChatOcrStatus, String> {
    let _op_guard = RuntimeOpGuard::acquire()?;
    let dir = standalone_runtime_dir().ok_or_else(|| "无法定位 %APPDATA% 目录".to_string())?;
    std::fs::create_dir_all(dir.join("Model")).map_err(|e| format!("创建运行时目录失败: {e}"))?;

    let emit_progress = |pct: u8,
                         current_file: &str,
                         file_index: usize,
                         total_files: usize,
                         downloaded: u64,
                         total: u64,
                         status: &str,
                         error: Option<String>| {
        let _ = app.emit(
            "wechat-ocr:download-progress",
            WeChatOcrDownloadProgress {
                percent: pct,
                current_file: current_file.to_string(),
                file_index,
                total_files,
                downloaded_bytes: downloaded,
                total_bytes: total,
                status: status.to_string(),
                error,
            },
        );
    };

    // Fast path: download NuGet package directly from Azure CDN (~10-13 MB/s) and extract x64 wco_data
    if mirror != "github" {
        match download_from_nuget_cdn(&dir, &emit_progress).await {
            Ok(()) => {
                emit_progress(100, "", 1, 1, 60_815_689, 60_815_689, "done", None);
                drop(_op_guard);
                return Ok(detect_local_wechat_ocr(resource_dir));
            }
            Err(err) => {
                eprintln!("[PinTrans] NuGet CDN download failed ({err}), falling back to GitHub raw");
            }
        }
    }

    // Fallback path: download the 9 x64 files individually from GitHub raw / mirrors
    let client = reqwest::Client::builder()
        .read_timeout(Duration::from_secs(45))
        .connect_timeout(Duration::from_secs(15))
        .user_agent("PinTrans/0.3")
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

    let total_files = WCO_DATA_FILES.len();
    let total_bytes: u64 = WCO_DATA_FILES.iter().map(|(_, sz)| *sz).sum();
    let mut completed_bytes: u64 = 0;
    let mut last_pct: u8 = 255;
    let mut preferred_prefix_idx: usize = 0;

    for (idx, &(rel_path, min_expected_len)) in WCO_DATA_FILES.iter().enumerate() {
        let dest = dir.join(rel_path);
        if dest.is_file() && dest.metadata().map(|m| m.len() >= min_expected_len).unwrap_or(false) {
            completed_bytes += min_expected_len;
            let pct = ((completed_bytes * 100) / total_bytes.max(1)).min(99) as u8;
            if pct != last_pct {
                last_pct = pct;
                emit_progress(
                    pct,
                    rel_path,
                    idx + 1,
                    total_files,
                    completed_bytes,
                    total_bytes,
                    "downloading",
                    None,
                );
            }
            continue;
        }

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }

        let direct_url = format!("{WCO_RAW_BASE}/{rel_path}");
        let urls: Vec<String> = if mirror == "github" {
            vec![direct_url]
        } else {
            vec![
                format!("https://gh-proxy.com/{direct_url}"),
                format!("https://ghproxy.net/{direct_url}"),
                direct_url,
            ]
        };

        let mut resp_opt = None;
        let mut last_err = String::new();
        for offset in 0..urls.len() {
            let url_idx = (preferred_prefix_idx + offset) % urls.len();
            let url = &urls[url_idx];
            match client.get(url).send().await {
                Ok(r) if r.status().is_success() => {
                    preferred_prefix_idx = url_idx;
                    resp_opt = Some(r);
                    break;
                }
                Ok(r) => {
                    last_err = format!("HTTP {} ({url})", r.status());
                }
                Err(e) => {
                    last_err = format!("{e} ({url})");
                }
            }
        }

        let err_pct = if last_pct > 99 { 0 } else { last_pct };
        let resp = match resp_opt {
            Some(r) => r,
            None => {
                let err_msg = format!("下载 {rel_path} 失败: {last_err}");
                emit_progress(
                    err_pct,
                    rel_path,
                    idx + 1,
                    total_files,
                    completed_bytes,
                    total_bytes,
                    "error",
                    Some(err_msg.clone()),
                );
                return Err(err_msg);
            }
        };

        let part_path = dest.with_extension("part");
        let mut file_buf = Vec::with_capacity(min_expected_len as usize);
        let mut stream = resp.bytes_stream();
        let mut file_downloaded: u64 = 0;

        while let Some(chunk) = stream.next().await {
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    let err_msg = format!("读取 {rel_path} 数据流失败: {e}");
                    let cur_pct = if last_pct > 99 { 0 } else { last_pct };
                    emit_progress(
                        cur_pct,
                        rel_path,
                        idx + 1,
                        total_files,
                        completed_bytes + file_downloaded,
                        total_bytes,
                        "error",
                        Some(err_msg.clone()),
                    );
                    return Err(err_msg);
                }
            };
            file_buf.extend_from_slice(&bytes);
            file_downloaded += bytes.len() as u64;

            let overall = (completed_bytes + file_downloaded).min(total_bytes);
            let pct = ((overall * 100) / total_bytes.max(1)).min(99) as u8;
            if pct != last_pct {
                last_pct = pct;
                emit_progress(
                    pct,
                    rel_path,
                    idx + 1,
                    total_files,
                    overall,
                    total_bytes,
                    "downloading",
                    None,
                );
            }
        }

        if (file_buf.len() as u64) < min_expected_len {
            let err_msg = format!(
                "文件 {rel_path} 下载不完整（实际 {} 字节，预期至少 {} 字节）",
                file_buf.len(),
                min_expected_len
            );
            let cur_pct = if last_pct > 99 { 0 } else { last_pct };
            emit_progress(
                cur_pct,
                rel_path,
                idx + 1,
                total_files,
                completed_bytes,
                total_bytes,
                "error",
                Some(err_msg.clone()),
            );
            return Err(err_msg);
        }

        std::fs::write(&part_path, &file_buf).map_err(|e| format!("写入临时文件失败: {e}"))?;
        replace_file_or_keep_identical(&part_path, &dest)?;
        completed_bytes += min_expected_len;
    }

    emit_progress(100, "", total_files, total_files, total_bytes, total_bytes, "done", None);
    drop(_op_guard);
    Ok(detect_local_wechat_ocr(resource_dir))
}

async fn download_from_nuget_cdn<F>(dir: &Path, emit_progress: &F) -> Result<(), String>
where
    F: Fn(u8, &str, usize, usize, u64, u64, &str, Option<String>),
{
    use std::io::Write;

    // Prefer direct connection to Microsoft Azure CDN (api.nuget.org) first for 10+ MB/s speed in CN,
    // falling back to system proxy client if direct connection fails.
    // Use read_timeout (idle per-chunk) instead of a fixed total timeout so slower links never abort mid-file.
    let direct_client = reqwest::Client::builder()
        .no_proxy()
        .read_timeout(Duration::from_secs(45))
        .connect_timeout(Duration::from_secs(12))
        .user_agent("PinTrans/0.3")
        .build()
        .map_err(|e| e.to_string())?;
    let proxy_client = reqwest::Client::builder()
        .read_timeout(Duration::from_secs(45))
        .connect_timeout(Duration::from_secs(20))
        .user_agent("PinTrans/0.3")
        .build()
        .map_err(|e| e.to_string())?;

    let resp = match direct_client.get(WCO_NUGET_URL).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => {
            let r = proxy_client
                .get(WCO_NUGET_URL)
                .send()
                .await
                .map_err(|e| format!("NuGet 请求失败: {e}"))?;
            if !r.status().is_success() {
                return Err(format!("NuGet 返回 HTTP {}", r.status()));
            }
            r
        }
    };

    let total = resp.content_length().unwrap_or(141_677_472);
    let nupkg_path = dir.join("wechatocr.nupkg.part");
    let mut downloaded = 0u64;

    let write_res: Result<(), String> = async {
        let mut out_file =
            std::fs::File::create(&nupkg_path).map_err(|e| format!("创建临时包文件失败: {e}"))?;
        let mut last_pct = 255u8;
        let mut stream = resp.bytes_stream();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| format!("NuGet 数据流读取失败: {e}"))?;
            out_file
                .write_all(&bytes)
                .map_err(|e| format!("写入临时包失败: {e}"))?;
            downloaded += bytes.len() as u64;
            let pct = ((downloaded * 90) / total.max(1)).min(90) as u8;
            if pct != last_pct {
                last_pct = pct;
                emit_progress(
                    pct,
                    "WeChatOcr.nupkg (NuGet CDN)",
                    1,
                    1,
                    downloaded,
                    total,
                    "downloading",
                    None,
                );
            }
        }
        Ok(())
    }
    .await;

    // File handle `out_file` is guaranteed dropped above before any Windows remove_file cleanup
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&nupkg_path);
        return Err(err);
    }

    emit_progress(92, "WeChatOcr.nupkg", 1, 1, downloaded, total, "verifying", None);

    let dir_owned = dir.to_path_buf();
    let nupkg_owned = nupkg_path.clone();
    let extract_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        extract_wco_data_from_zip(&nupkg_owned, &dir_owned)
    })
    .await
    .map_err(|e| format!("解压任务异常: {e}"))?;

    let _ = std::fs::remove_file(&nupkg_path);
    extract_res
}

/// Minimal, zero-extra-dependency ZIP Central Directory extractor using already-bundled `flate2`.
/// Extracts only the 9 `content/wco_data/*` x64 files from the downloaded `.nupkg` archive
/// with full bounds, uncompressed-size, and CRC-32 verification.
pub(crate) fn extract_wco_data_from_zip(zip_path: &Path, dst_dir: &Path) -> Result<(), String> {
    use flate2::read::DeflateDecoder;
    use flate2::Crc;
    use std::io::{Read, Seek, SeekFrom, Write};

    const MAX_CD_SIZE: usize = 16 * 1024 * 1024;

    fn read_u16_le(b: &[u8]) -> u16 {
        u16::from_le_bytes([b[0], b[1]])
    }
    fn read_u32_le(b: &[u8]) -> u32 {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    let mut f = std::fs::File::open(zip_path).map_err(|e| format!("打开下载包失败: {e}"))?;
    let file_len = f
        .metadata()
        .map_err(|e| format!("读取下载包大小失败: {e}"))?
        .len();
    if file_len < 22 {
        return Err("下载包不是有效的 ZIP 文件".to_string());
    }

    // Locate End of Central Directory record (EOCD signature 0x06054b50) in last <=65KB
    let tail_len = file_len.min(65_557) as usize;
    f.seek(SeekFrom::Start(file_len - tail_len as u64))
        .map_err(|e| e.to_string())?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;

    let eocd_pos = (0..=tail_len - 22)
        .rev()
        .find(|&i| {
            &tail[i..i + 4] == b"PK\x05\x06"
                && i + 22 + (read_u16_le(&tail[i + 20..i + 22]) as usize) == tail_len
        })
        .ok_or_else(|| "ZIP 文件缺少有效的中央目录结束标记 (EOCD)".to_string())?;
    let cd_size = read_u32_le(&tail[eocd_pos + 12..eocd_pos + 16]) as usize;
    let cd_offset = read_u32_le(&tail[eocd_pos + 16..eocd_pos + 20]) as u64;

    if cd_size > MAX_CD_SIZE || cd_offset.checked_add(cd_size as u64).map(|end| end > file_len).unwrap_or(true) {
        return Err("ZIP 中央目录范围非法或损坏".to_string());
    }

    f.seek(SeekFrom::Start(cd_offset)).map_err(|e| e.to_string())?;
    let mut cd = vec![0u8; cd_size];
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;

    // Map wanted entry names -> (rel_path, min_len)
    let wanted: HashMap<String, (&str, u64)> = WCO_DATA_FILES
        .iter()
        .map(|&(rel, min_len)| (format!("content/wco_data/{rel}"), (rel, min_len)))
        .collect();
    let mut extracted = HashSet::new();

    let mut pos = 0usize;
    while pos + 46 <= cd.len() {
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let method = read_u16_le(&cd[pos + 10..pos + 12]);
        let expected_crc = read_u32_le(&cd[pos + 16..pos + 20]);
        let comp_size = read_u32_le(&cd[pos + 20..pos + 24]) as u64;
        let uncomp_size = read_u32_le(&cd[pos + 24..pos + 28]) as u64;
        let name_len = read_u16_le(&cd[pos + 28..pos + 30]) as usize;
        let extra_len = read_u16_le(&cd[pos + 30..pos + 32]) as usize;
        let comment_len = read_u16_le(&cd[pos + 32..pos + 34]) as usize;
        let local_header_off = read_u32_le(&cd[pos + 42..pos + 46]) as u64;

        let name_end = pos + 46 + name_len;
        if name_end > cd.len() {
            break;
        }
        let name = String::from_utf8_lossy(&cd[pos + 46..name_end]).to_string();
        pos = name_end + extra_len + comment_len;

        if let Some(&(rel, min_len)) = wanted.get(&name) {
            if extracted.contains(rel) {
                continue;
            }
            if local_header_off.checked_add(30).map(|end| end > file_len).unwrap_or(true) {
                return Err(format!("ZIP 条目偏移越界: {name}"));
            }
            f.seek(SeekFrom::Start(local_header_off))
                .map_err(|e| e.to_string())?;
            let mut lfh = [0u8; 30];
            f.read_exact(&mut lfh).map_err(|e| e.to_string())?;
            if &lfh[0..4] != b"PK\x03\x04" {
                return Err(format!("ZIP 条目头损坏: {name}"));
            }
            let lfh_name_len = read_u16_le(&lfh[26..28]) as u64;
            let lfh_extra_len = read_u16_le(&lfh[28..30]) as u64;
            let data_off = local_header_off + 30 + lfh_name_len + lfh_extra_len;
            if data_off.checked_add(comp_size).map(|end| end > file_len).unwrap_or(true) {
                return Err(format!("ZIP 条目数据越界: {name}"));
            }
            f.seek(SeekFrom::Start(data_off)).map_err(|e| e.to_string())?;

            let dst = dst_dir.join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let part = dst.with_extension("part");

            let mut crc = Crc::new();
            let copy_res: Result<u64, String> = (|| {
                let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
                let mut buf = [0u8; 64 * 1024];
                let mut total_written = 0u64;
                let mut limited = (&f).take(comp_size);
                match method {
                    0 => loop {
                        let n = limited.read(&mut buf).map_err(|e| e.to_string())?;
                        if n == 0 {
                            break;
                        }
                        crc.update(&buf[..n]);
                        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                        total_written += n as u64;
                    },
                    8 => {
                        let mut dec = DeflateDecoder::new(limited);
                        loop {
                            let n = dec.read(&mut buf).map_err(|e| e.to_string())?;
                            if n == 0 {
                                break;
                            }
                            crc.update(&buf[..n]);
                            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                            total_written += n as u64;
                        }
                    }
                    other => return Err(format!("不支持的 ZIP 压缩方式 ({other}): {name}")),
                }
                Ok(total_written)
            })();

            // File handle `out` is dropped before any cleanup or rename
            let copied = match copy_res {
                Ok(n) => n,
                Err(e) => {
                    let _ = std::fs::remove_file(&part);
                    return Err(e);
                }
            };

            if copied != uncomp_size || copied < min_len {
                let _ = std::fs::remove_file(&part);
                return Err(format!(
                    "解压文件 {rel} 大小校验失败（实际 {copied} B，预期 {uncomp_size} B）"
                ));
            }
            if crc.sum() != expected_crc {
                let _ = std::fs::remove_file(&part);
                return Err(format!("解压文件 {rel} CRC-32 校验失败"));
            }

            replace_file_or_keep_identical(&part, &dst)?;
            extracted.insert(rel);
        }
    }

    if extracted.len() < WCO_DATA_FILES.len() {
        let missing: Vec<&str> = WCO_DATA_FILES
            .iter()
            .map(|(r, _)| *r)
            .filter(|r| !extracted.contains(r))
            .collect();
        return Err(format!("运行包缺少必要文件: {}", missing.join(", ")));
    }
    Ok(())
}

/// Stops any active WeChatOCR worker and removes the standalone runtime directory.
pub fn delete_standalone_runtime(resource_dir: Option<&Path>) -> Result<WeChatOcrStatus, String> {
    let _op_guard = RuntimeOpGuard::acquire()?;
    shutdown_wechat_worker();
    std::thread::sleep(Duration::from_millis(120));

    if let Some(dir) = standalone_runtime_dir() {
        if dir.exists() {
            // Remove WeChatOCR.exe and Model/ first so runtime is immediately marked uninstalled
            // even if mmmojo_64.dll was already loaded in-process during this session.
            let _ = std::fs::remove_dir_all(dir.join("Model"));
            let _ = std::fs::remove_file(dir.join("WeChatOCR.exe"));
            let _ = std::fs::remove_file(dir.join("x64.config"));
            let _ = std::fs::remove_file(dir.join("mmmojo_64.dll"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
    drop(_op_guard);
    Ok(detect_local_wechat_ocr(resource_dir))
}

// ============================================================================
// Native Win64 MMMojo + WeChatOCR.exe Persistent Bridge
// ============================================================================

#[cfg(windows)]
mod native_bridge {
    use super::*;
    use std::ffi::{c_void, CString};

    const MM_METHOD_PUSH: i32 = 1;
    const REQUEST_ID_OCR_PUSH: u32 = 1;

    const CB_USER_DATA: i32 = 0;
    const CB_READ_PUSH: i32 = 1;
    const CB_READ_PULL: i32 = 2;
    const CB_READ_SHARED: i32 = 3;
    const CB_REMOTE_CONNECT: i32 = 4;
    const CB_REMOTE_DISCONNECT: i32 = 5;
    const CB_REMOTE_PROCESS_LAUNCHED: i32 = 6;
    const CB_REMOTE_PROCESS_LAUNCH_FAILED: i32 = 7;
    const CB_REMOTE_MOJO_ERROR: i32 = 8;

    const INIT_PARAM_HOST_PROCESS: i32 = 0;
    const INIT_PARAM_EXE_PATH: i32 = 2;

    type FnInitializeMMMojo = unsafe extern "C" fn(i32, *const c_void);
    type FnShutdownMMMojo = unsafe extern "C" fn();
    type FnCreateMMMojoEnvironment = unsafe extern "C" fn() -> *mut c_void;
    type FnSetMMMojoEnvironmentCallbacks = unsafe extern "C" fn(*mut c_void, i32, *const c_void);
    type FnSetMMMojoEnvironmentInitParams = unsafe extern "C" fn(*mut c_void, i32, *const c_void);
    type FnAppendMMSubProcessSwitchNative = unsafe extern "C" fn(*mut c_void, *const i8, *const u16);
    type FnStartMMMojoEnvironment = unsafe extern "C" fn(*mut c_void);
    type FnStopMMMojoEnvironment = unsafe extern "C" fn(*mut c_void);
    type FnRemoveMMMojoEnvironment = unsafe extern "C" fn(*mut c_void);
    type FnGetMMMojoReadInfoRequest = unsafe extern "C" fn(*const c_void, *mut u32) -> *const u8;
    type FnRemoveMMMojoReadInfo = unsafe extern "C" fn(*const c_void);
    type FnCreateMMMojoWriteInfo = unsafe extern "C" fn(i32, i32, u32) -> *mut c_void;
    type FnGetMMMojoWriteInfoRequest = unsafe extern "C" fn(*mut c_void, u32) -> *mut u8;
    type FnRemoveMMMojoWriteInfo = unsafe extern "C" fn(*mut c_void);
    type FnSendMMMojoWriteInfo = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8;

    struct MmmojoApi {
        _module: HMODULE,
        loaded_path: PathBuf,
        _initialize: FnInitializeMMMojo,
        _shutdown: FnShutdownMMMojo,
        create_env: FnCreateMMMojoEnvironment,
        set_callbacks: FnSetMMMojoEnvironmentCallbacks,
        set_init_params: FnSetMMMojoEnvironmentInitParams,
        append_switch: FnAppendMMSubProcessSwitchNative,
        start_env: FnStartMMMojoEnvironment,
        stop_env: FnStopMMMojoEnvironment,
        remove_env: FnRemoveMMMojoEnvironment,
        get_read_request: FnGetMMMojoReadInfoRequest,
        remove_read_info: FnRemoveMMMojoReadInfo,
        create_write_info: FnCreateMMMojoWriteInfo,
        get_write_request: FnGetMMMojoWriteInfoRequest,
        remove_write_info: FnRemoveMMMojoWriteInfo,
        send_write_info: FnSendMMMojoWriteInfo,
    }

    unsafe impl Send for MmmojoApi {}
    unsafe impl Sync for MmmojoApi {}

    static MMMOJO_API: OnceLock<MmmojoApi> = OnceLock::new();
    static MMMOJO_INIT_LOCK: Mutex<()> = Mutex::new(());

    unsafe fn load_sym<T: Copy>(module: HMODULE, name: &'static [u8]) -> Result<T, String> {
        let proc = GetProcAddress(module, PCSTR(name.as_ptr()));
        match proc {
            Some(f) => Ok(std::mem::transmute_copy(&f)),
            None => {
                let s = String::from_utf8_lossy(name);
                Err(format!("mmmojo_64.dll 缺少导出函数: {}", s.trim_end_matches('\0')))
            }
        }
    }

    fn get_or_load_mmmojo(dll_path: &Path) -> Result<&'static MmmojoApi, String> {
        if let Some(api) = MMMOJO_API.get() {
            return Ok(api);
        }
        let _guard = MMMOJO_INIT_LOCK.lock();
        if let Some(api) = MMMOJO_API.get() {
            return Ok(api);
        }

        let wide_path: Vec<u16> = dll_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            // Use LoadLibraryExW with DLL_LOAD_DIR so sibling dependencies resolve from the runtime
            // folder without mutating process-wide SetDllDirectoryW state across threads.
            let module = LoadLibraryExW(
                PCWSTR(wide_path.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
            .map_err(|e| format!("加载 mmmojo_64.dll 失败 ({}): {e}", dll_path.display()))?;

            let loaded = (|| -> Result<MmmojoApi, String> {
                Ok(MmmojoApi {
                    _module: module,
                    loaded_path: dll_path.to_path_buf(),
                    _initialize: load_sym(module, b"InitializeMMMojo\0")?,
                    _shutdown: load_sym(module, b"ShutdownMMMojo\0")?,
                    create_env: load_sym(module, b"CreateMMMojoEnvironment\0")?,
                    set_callbacks: load_sym(module, b"SetMMMojoEnvironmentCallbacks\0")?,
                    set_init_params: load_sym(module, b"SetMMMojoEnvironmentInitParams\0")?,
                    append_switch: load_sym(module, b"AppendMMSubProcessSwitchNative\0")?,
                    start_env: load_sym(module, b"StartMMMojoEnvironment\0")?,
                    stop_env: load_sym(module, b"StopMMMojoEnvironment\0")?,
                    remove_env: load_sym(module, b"RemoveMMMojoEnvironment\0")?,
                    get_read_request: load_sym(module, b"GetMMMojoReadInfoRequest\0")?,
                    remove_read_info: load_sym(module, b"RemoveMMMojoReadInfo\0")?,
                    create_write_info: load_sym(module, b"CreateMMMojoWriteInfo\0")?,
                    get_write_request: load_sym(module, b"GetMMMojoWriteInfoRequest\0")?,
                    remove_write_info: load_sym(module, b"RemoveMMMojoWriteInfo\0")?,
                    send_write_info: load_sym(module, b"SendMMMojoWriteInfo\0")?,
                })
            })();

            let api = match loaded {
                Ok(a) => a,
                Err(err) => {
                    let _ = FreeLibrary(module);
                    return Err(err);
                }
            };

            (api._initialize)(0, std::ptr::null());
            let _ = MMMOJO_API.set(api);
        }

        MMMOJO_API
            .get()
            .ok_or_else(|| "MMMojo 初始化失败".to_string())
    }

    struct CallbackShared {
        api: &'static MmmojoApi,
        connected: AtomicBool,
        launch_error: StdMutex<Option<String>>,
        connect_cv: Condvar,
        connect_lock: StdMutex<bool>,
        pending: StdMutex<HashMap<i32, mpsc::Sender<Result<WxOcrResponse, String>>>>,
    }

    unsafe extern "C" fn cb_read_push(
        _request_id: u32,
        request_info: *const c_void,
        user_data: *mut c_void,
    ) {
        let _ = std::panic::catch_unwind(|| {
            if user_data.is_null() || request_info.is_null() {
                return;
            }
            let shared = &*(user_data as *const CallbackShared);
            let mut pb_size: u32 = 0;
            let pb_ptr = (shared.api.get_read_request)(request_info, &mut pb_size);
            let payload: Option<Vec<u8>> = if !pb_ptr.is_null() && pb_size > 0 {
                Some(std::slice::from_raw_parts(pb_ptr, pb_size as usize).to_vec())
            } else {
                None
            };
            (shared.api.remove_read_info)(request_info);

            let Some(bytes) = payload else {
                return;
            };
            let Ok(resp) = decode_ocr_response(&bytes) else {
                return;
            };
            // WeChatOCR sends an initial handshake push with type == 1; ignore it.
            if resp.msg_type == 1 && !resp.has_ocr_result {
                return;
            }
            let sender = {
                let mut map = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
                map.remove(&resp.task_id)
            };
            if let Some(tx) = sender {
                let _ = tx.send(Ok(resp));
            }
        });
    }

    unsafe extern "C" fn cb_read_pull(
        _request_id: u32,
        request_info: *const c_void,
        user_data: *mut c_void,
    ) {
        let _ = std::panic::catch_unwind(|| {
            if !user_data.is_null() && !request_info.is_null() {
                let shared = &*(user_data as *const CallbackShared);
                (shared.api.remove_read_info)(request_info);
            }
        });
    }

    unsafe extern "C" fn cb_read_shared(
        _request_id: u32,
        request_info: *const c_void,
        user_data: *mut c_void,
    ) {
        let _ = std::panic::catch_unwind(|| {
            if !user_data.is_null() && !request_info.is_null() {
                let shared = &*(user_data as *const CallbackShared);
                (shared.api.remove_read_info)(request_info);
            }
        });
    }

    unsafe extern "C" fn cb_remote_connect(is_connected: u8, user_data: *mut c_void) {
        let _ = std::panic::catch_unwind(|| {
            if user_data.is_null() {
                return;
            }
            let shared = &*(user_data as *const CallbackShared);
            let ok = is_connected != 0;
            shared.connected.store(ok, AtomicOrdering::SeqCst);
            if !ok {
                if let Ok(mut err_g) = shared.launch_error.lock() {
                    if err_g.is_none() {
                        *err_g = Some("WeChatOCR.exe 拒绝建立 Mojo 连接".to_string());
                    }
                }
            }
            if let Ok(mut guard) = shared.connect_lock.lock() {
                *guard = true;
                shared.connect_cv.notify_all();
            }
        });
    }

    unsafe extern "C" fn cb_remote_disconnect(user_data: *mut c_void) {
        let _ = std::panic::catch_unwind(|| {
            if user_data.is_null() {
                return;
            }
            let shared = &*(user_data as *const CallbackShared);
            shared.connected.store(false, AtomicOrdering::SeqCst);
            let drained: Vec<_> = {
                let mut map = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
                map.drain().map(|(_, tx)| tx).collect()
            };
            for tx in drained {
                let _ = tx.send(Err("WeChatOCR 子进程连接已断开".to_string()));
            }
        });
    }

    unsafe extern "C" fn cb_remote_process_launched(_user_data: *mut c_void) {}

    unsafe extern "C" fn cb_remote_launch_failed(error_code: i32, user_data: *mut c_void) {
        let _ = std::panic::catch_unwind(|| {
            if user_data.is_null() {
                return;
            }
            let shared = &*(user_data as *const CallbackShared);
            if let Ok(mut err_g) = shared.launch_error.lock() {
                *err_g = Some(format!("WeChatOCR.exe 启动失败 (code={error_code})"));
            }
            if let Ok(mut guard) = shared.connect_lock.lock() {
                *guard = true;
                shared.connect_cv.notify_all();
            }
        });
    }

    unsafe extern "C" fn cb_remote_mojo_error(
        error_buf: *const u8,
        error_size: i32,
        user_data: *mut c_void,
    ) {
        let _ = std::panic::catch_unwind(|| {
            if user_data.is_null() {
                return;
            }
            let shared = &*(user_data as *const CallbackShared);
            let msg = if !error_buf.is_null() && error_size > 0 {
                let slice = std::slice::from_raw_parts(error_buf, error_size as usize);
                String::from_utf8_lossy(slice).to_string()
            } else {
                "未知 Mojo IPC 错误".to_string()
            };
            let full = format!("WeChatOCR Mojo 错误: {msg}");
            if let Ok(mut err_g) = shared.launch_error.lock() {
                if err_g.is_none() {
                    *err_g = Some(full.clone());
                }
            }
            if !shared.connected.load(AtomicOrdering::SeqCst) {
                if let Ok(mut guard) = shared.connect_lock.lock() {
                    *guard = true;
                    shared.connect_cv.notify_all();
                }
            }
            let drained: Vec<_> = {
                let mut map = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
                map.drain().map(|(_, tx)| tx).collect()
            };
            for tx in drained {
                let _ = tx.send(Err(full.clone()));
            }
        });
    }

    struct PersistentSession {
        api: &'static MmmojoApi,
        env: *mut c_void,
        exe_path: PathBuf,
        /// Owned raw pointer to `CallbackShared`, reclaimed in `Drop` ONLY after `stop_env` +
        /// `remove_env` finish so moving `PersistentSession` never violates `Box` noalias rules.
        shared: *mut CallbackShared,
        _exe_wide: Vec<u16>,
        _switch_key: CString,
        _lib_dir_wide: Vec<u16>,
        next_task_id: AtomicI32,
    }

    unsafe impl Send for PersistentSession {}

    impl PersistentSession {
        #[inline]
        fn shared(&self) -> &CallbackShared {
            unsafe { &*self.shared }
        }

        fn start(rt: &ResolvedWeChatRuntime) -> Result<Self, String> {
            let api = get_or_load_mmmojo(&rt.mmmojo_path)?;
            if api.loaded_path != rt.mmmojo_path {
                // MMMojo is already initialized in-process with another mmmojo_64.dll; still compatible.
            }

            let shared_ptr = Box::into_raw(Box::new(CallbackShared {
                api,
                connected: AtomicBool::new(false),
                launch_error: StdMutex::new(None),
                connect_cv: Condvar::new(),
                connect_lock: StdMutex::new(false),
                pending: StdMutex::new(HashMap::new()),
            }));

            let exe_wide: Vec<u16> = rt
                .exe_path
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let switch_key = match CString::new("user-lib-dir") {
                Ok(s) => s,
                Err(e) => {
                    unsafe { drop(Box::from_raw(shared_ptr)) };
                    return Err(e.to_string());
                }
            };
            let lib_dir_wide: Vec<u16> = rt
                .user_lib_dir
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();

            let env = unsafe { (api.create_env)() };
            if env.is_null() {
                unsafe { drop(Box::from_raw(shared_ptr)) };
                return Err("CreateMMMojoEnvironment 返回空指针".to_string());
            }

            let user_data_ptr = shared_ptr as *const c_void;
            unsafe {
                (api.set_callbacks)(env, CB_USER_DATA, user_data_ptr);
                (api.set_callbacks)(env, CB_READ_PUSH, cb_read_push as *const c_void);
                (api.set_callbacks)(env, CB_READ_PULL, cb_read_pull as *const c_void);
                (api.set_callbacks)(env, CB_READ_SHARED, cb_read_shared as *const c_void);
                (api.set_callbacks)(env, CB_REMOTE_CONNECT, cb_remote_connect as *const c_void);
                (api.set_callbacks)(
                    env,
                    CB_REMOTE_DISCONNECT,
                    cb_remote_disconnect as *const c_void,
                );
                (api.set_callbacks)(
                    env,
                    CB_REMOTE_PROCESS_LAUNCHED,
                    cb_remote_process_launched as *const c_void,
                );
                (api.set_callbacks)(
                    env,
                    CB_REMOTE_PROCESS_LAUNCH_FAILED,
                    cb_remote_launch_failed as *const c_void,
                );
                (api.set_callbacks)(
                    env,
                    CB_REMOTE_MOJO_ERROR,
                    cb_remote_mojo_error as *const c_void,
                );

                (api.set_init_params)(env, INIT_PARAM_HOST_PROCESS, 1usize as *const c_void);
                (api.set_init_params)(env, INIT_PARAM_EXE_PATH, exe_wide.as_ptr() as *const c_void);
                (api.append_switch)(env, switch_key.as_ptr(), lib_dir_wide.as_ptr());
                (api.start_env)(env);
            }

            let session = Self {
                api,
                env,
                exe_path: rt.exe_path.clone(),
                shared: shared_ptr,
                _exe_wide: exe_wide,
                _switch_key: switch_key,
                _lib_dir_wide: lib_dir_wide,
                next_task_id: AtomicI32::new(1),
            };

            // Wait up to 5 seconds for WeChatOCR.exe Mojo handshake
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut guard = session
                .shared()
                .connect_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while !*guard {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (g, _) = session
                    .shared()
                    .connect_cv
                    .wait_timeout(guard, deadline - now)
                    .unwrap_or_else(|e| e.into_inner());
                guard = g;
            }
            drop(guard);

            if !session.shared().connected.load(AtomicOrdering::SeqCst) {
                let reason = session
                    .shared()
                    .launch_error
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .unwrap_or_else(|| "等待 WeChatOCR.exe 建立 Mojo 连接超时".to_string());
                return Err(reason);
            }

            Ok(session)
        }

        fn is_healthy(&self, rt: &ResolvedWeChatRuntime) -> bool {
            self.exe_path == rt.exe_path && self.shared().connected.load(AtomicOrdering::SeqCst)
        }

        fn run_ocr_file(&self, img_path: &Path) -> Result<WxOcrResponse, String> {
            let task_id = self.next_task_id.fetch_add(1, AtomicOrdering::SeqCst);
            let task_id = if task_id <= 0 { 1 } else { task_id };
            let (tx, rx) = mpsc::channel::<Result<WxOcrResponse, String>>();
            {
                let mut map = self
                    .shared()
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                // Check connected INSIDE the pending lock to eliminate TOCTOU with cb_remote_disconnect
                if !self.shared().connected.load(AtomicOrdering::SeqCst) {
                    return Err("WeChatOCR 会话已断开".to_string());
                }
                map.insert(task_id, tx);
            }

            let path_str = img_path.to_string_lossy();
            let pb = encode_ocr_request(task_id, &path_str);

            let send_res = unsafe {
                let write_info =
                    (self.api.create_write_info)(MM_METHOD_PUSH, 0, REQUEST_ID_OCR_PUSH);
                if write_info.is_null() {
                    Err("CreateMMMojoWriteInfo 返回空指针".to_string())
                } else {
                    let req_ptr = (self.api.get_write_request)(write_info, pb.len() as u32);
                    if req_ptr.is_null() {
                        (self.api.remove_write_info)(write_info);
                        Err("GetMMMojoWriteInfoRequest 返回空指针".to_string())
                    } else {
                        std::ptr::copy_nonoverlapping(pb.as_ptr(), req_ptr, pb.len());
                        let ok = (self.api.send_write_info)(self.env, write_info) != 0;
                        if !ok {
                            (self.api.remove_write_info)(write_info);
                            Err("SendMMMojoWriteInfo 发送失败".to_string())
                        } else {
                            Ok(())
                        }
                    }
                }
            };

            if let Err(e) = send_res {
                let mut map = self
                    .shared()
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                map.remove(&task_id);
                return Err(e);
            }

            match rx.recv_timeout(Duration::from_secs(12)) {
                Ok(res) => res,
                Err(_) => {
                    let mut map = self
                        .shared()
                        .pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    map.remove(&task_id);
                    Err("WeChatOCR 识别超时（>12s）".to_string())
                }
            }
        }
    }

    impl Drop for PersistentSession {
        fn drop(&mut self) {
            if !self.env.is_null() {
                unsafe {
                    (self.api.stop_env)(self.env);
                    (self.api.remove_env)(self.env);
                }
                self.env = std::ptr::null_mut();
            }
            if !self.shared.is_null() {
                unsafe {
                    drop(Box::from_raw(self.shared));
                }
                self.shared = std::ptr::null_mut();
            }
        }
    }

    static WORKER_SESSION: OnceLock<Mutex<Option<PersistentSession>>> = OnceLock::new();

    struct TempPngGuard(PathBuf);
    impl Drop for TempPngGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    pub fn shutdown_worker() {
        if let Some(lock) = WORKER_SESSION.get() {
            let mut guard = lock.lock();
            *guard = None;
        }
    }

    pub fn recognize_png(png_bytes: &[u8], rt: &ResolvedWeChatRuntime) -> Result<OcrResult, String> {
        let started = Instant::now();
        let rgba = image::load_from_memory(png_bytes)
            .map_err(|e| format!("Decode PNG for WeChatOCR failed: {e}"))?
            .to_rgba8();
        let (img_w, img_h) = rgba.dimensions();

        // Write PNG bytes to a unique temp file (WeChatOCR reads image paths via Protobuf)
        let tmp_path = std::env::temp_dir().join(format!("pintrans_wxocr_{}.png", Uuid::new_v4()));
        std::fs::write(&tmp_path, png_bytes)
            .map_err(|e| format!("写入 WeChatOCR 临时图片失败: {e}"))?;
        let _tmp_guard = TempPngGuard(tmp_path.clone());

        let lock = WORKER_SESSION.get_or_init(|| Mutex::new(None));
        let mut guard = lock.lock();

        let mut last_err = None;
        for attempt in 0..2 {
            let needs_start = guard
                .as_ref()
                .map(|s| !s.is_healthy(rt))
                .unwrap_or(true);
            if needs_start {
                *guard = None;
                match PersistentSession::start(rt) {
                    Ok(sess) => *guard = Some(sess),
                    Err(e) => {
                        last_err = Some(e);
                        break;
                    }
                }
            }

            if let Some(ref sess) = *guard {
                match sess.run_ocr_file(&tmp_path) {
                    Ok(resp) => {
                        if resp.err_code != 0 {
                            return Err(format!("WeChatOCR 返回错误码: {}", resp.err_code));
                        }
                        return Ok(build_ocr_result(resp, &rgba, img_w, img_h, started));
                    }
                    Err(e) => {
                        last_err = Some(e);
                        // Drop broken session and retry once on attempt 0
                        *guard = None;
                        if attempt == 1 {
                            break;
                        }
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| "WeChatOCR 调用失败".to_string()))
    }

    fn build_ocr_result(
        resp: WxOcrResponse,
        rgba: &image::RgbaImage,
        img_w: u32,
        img_h: u32,
        started: Instant,
    ) -> OcrResult {
        let fw = img_w as f32;
        let fh = img_h as f32;

        let raw_lines: Vec<OcrLine> = resp
            .single_results
            .into_iter()
            .filter_map(|item| {
                let text = item.text.trim().to_string();
                if text.is_empty() {
                    return None;
                }

                let mut left = item.left.clamp(0.0, fw);
                let mut top = item.top.clamp(0.0, fh);
                let mut right = item.right.clamp(0.0, fw);
                let mut bottom = item.bottom.clamp(0.0, fh);

                let has_quad = item.quad.len() >= 4
                    && item.quad.iter().any(|p| p.x != 0.0 || p.y != 0.0);

                let quad = if has_quad {
                    let q = [
                        (item.quad[0].x.clamp(0.0, fw), item.quad[0].y.clamp(0.0, fh)),
                        (item.quad[1].x.clamp(0.0, fw), item.quad[1].y.clamp(0.0, fh)),
                        (item.quad[2].x.clamp(0.0, fw), item.quad[2].y.clamp(0.0, fh)),
                        (item.quad[3].x.clamp(0.0, fw), item.quad[3].y.clamp(0.0, fh)),
                    ];
                    if right <= left || bottom <= top {
                        left = q.iter().map(|p| p.0).fold(fw, f32::min);
                        right = q.iter().map(|p| p.0).fold(0.0f32, f32::max);
                        top = q.iter().map(|p| p.1).fold(fh, f32::min);
                        bottom = q.iter().map(|p| p.1).fold(0.0f32, f32::max);
                    }
                    q
                } else {
                    [(left, top), (right, top), (right, bottom), (left, bottom)]
                };

                let width = (right - left).max(1.0);
                let height = (bottom - top).max(1.0);
                let confidence = if item.confidence > 0.0 && item.confidence.is_finite() {
                    item.confidence.clamp(0.0, 1.0)
                } else {
                    0.95
                };

                Some(OcrLine {
                    id: String::new(),
                    text,
                    confidence,
                    quad,
                    bbox: BBox {
                        x: left,
                        y: top,
                        width,
                        height,
                    },
                })
            })
            .collect();

        let raw_lines = sort_ocr_lines_reading_order(raw_lines);

        let detected_lang = detect_primary_language(&raw_lines);
        let paragraphs = cluster_lines_into_paragraphs(&raw_lines, Some(rgba));

        OcrResult {
            image_width: img_w,
            image_height: img_h,
            detected_lang,
            engine_used: "WeChatOCR".to_string(),
            fallback_notice: None,
            elapsed_ms: started.elapsed().as_millis() as u64,
            paragraphs,
            raw_lines,
        }
    }
}

/// Sorts OCR lines into natural top-to-bottom, left-to-right reading order using a strict
/// total-order two-pass algorithm (safe under Rust driftsort; never violates transitivity).
pub(crate) fn sort_ocr_lines_reading_order(mut lines: Vec<OcrLine>) -> Vec<OcrLine> {
    lines.sort_by(|a, b| {
        a.bbox
            .y
            .total_cmp(&b.bbox.y)
            .then_with(|| a.bbox.x.total_cmp(&b.bbox.x))
    });

    let mut ordered = Vec::with_capacity(lines.len());
    let mut row: Vec<OcrLine> = Vec::new();
    for line in lines {
        if let Some(first) = row.first() {
            let line_tol = (first.bbox.height.min(line.bbox.height) * 0.5).max(8.0);
            if (line.bbox.y - first.bbox.y).abs() <= line_tol {
                row.push(line);
                continue;
            }
            row.sort_by(|a, b| a.bbox.x.total_cmp(&b.bbox.x));
            ordered.append(&mut row);
        }
        row.push(line);
    }
    if !row.is_empty() {
        row.sort_by(|a, b| a.bbox.x.total_cmp(&b.bbox.x));
        ordered.append(&mut row);
    }
    for (idx, line) in ordered.iter_mut().enumerate() {
        line.id = format!("l-{idx}");
    }
    ordered
}

pub fn shutdown_wechat_worker() {
    #[cfg(windows)]
    native_bridge::shutdown_worker();
}

pub fn recognize_with_wechat(
    png_bytes: &[u8],
    resource_dir: Option<&Path>,
) -> Result<OcrResult, String> {
    #[cfg(windows)]
    {
        let rt = resolve_runnable_runtime(resource_dir).ok_or_else(|| {
            "尚未安装 WeChatOCR 独立运行时（请在设置 → OCR 引擎中点击下载）".to_string()
        })?;
        native_bridge::recognize_png(png_bytes, &rt)
    }
    #[cfg(not(windows))]
    {
        let _ = (png_bytes, resource_dir);
        Err("WeChatOCR is only supported on Windows".to_string())
    }
}

// ============================================================================
// Local PC WeChat 3.x / 4.x Path Discovery Helpers
// ============================================================================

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
