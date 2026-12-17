use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

use crate::state::AppState;

pub const DEFAULT_GITHUB_REPO: &str = "Yuke08/PinTrans";
pub const DEFAULT_RELEASES_PAGE_URL: &str = "https://github.com/Yuke08/PinTrans/releases";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub tag_name: String,
    pub release_name: String,
    pub has_update: bool,
    pub published_at: Option<String>,
    pub release_notes: String,
    pub release_url: String,
    pub asset_name: Option<String>,
    pub asset_size: Option<u64>,
    pub download_url: Option<String>,
    pub checked_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownloadProgress {
    pub percent: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub status: String, // "downloading" | "verifying" | "launching" | "done" | "error"
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    html_url: String,
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

pub fn current_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

pub fn normalize_version(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    without_prefix.trim().to_string()
}

pub fn parse_version(raw: &str) -> Option<ParsedVersion> {
    let norm = normalize_version(raw);
    if norm.is_empty() {
        return None;
    }
    // Strip build metadata (+...)
    let without_build = norm.split('+').next().unwrap_or(&norm);
    let mut split_pre = without_build.splitn(2, '-');
    let core = split_pre.next()?;
    let prerelease = split_pre
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = nums.next().unwrap_or("0").parse::<u64>().ok()?;

    // Reject extra non-numeric trailing segments
    if nums.any(|seg| seg.parse::<u64>().is_err()) {
        return None;
    }

    Some(ParsedVersion {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let a_ids: Vec<&str> = a.split('.').collect();
    let b_ids: Vec<&str> = b.split('.').collect();
    for (ai, bi) in a_ids.iter().zip(b_ids.iter()) {
        let ord = match (ai.parse::<u64>(), bi.parse::<u64>()) {
            (Ok(an), Ok(bn)) => an.cmp(&bn),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => ai.cmp(bi),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a_ids.len().cmp(&b_ids.len())
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_version(current), parse_version(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => {
            let cur_norm = normalize_version(current);
            let lat_norm = normalize_version(latest);
            !lat_norm.is_empty() && cur_norm != lat_norm
        }
    }
}

fn pick_windows_installer(assets: &[GitHubAsset]) -> Option<&GitHubAsset> {
    // 1. Prefer x64 NSIS setup .exe (e.g. PinTrans_0.2.0_x64-setup.exe)
    if let Some(asset) = assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n.ends_with(".exe") && n.contains("setup") && (n.contains("x64") || n.contains("x86_64"))
    }) {
        return Some(asset);
    }
    // 2. Any setup .exe
    if let Some(asset) = assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n.ends_with(".exe") && n.contains("setup")
    }) {
        return Some(asset);
    }
    // 3. Any .exe
    if let Some(asset) = assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
    {
        return Some(asset);
    }
    // 4. Fallback to .msi
    assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".msi"))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn resolve_release_api_url() -> String {
    if let Ok(custom) = std::env::var("PINTRANS_UPDATE_API_URL") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    format!("https://api.github.com/repos/{DEFAULT_GITHUB_REPO}/releases/latest")
}

fn is_allowed_download_url(url: &str, allow_loopback: bool) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    if trimmed.starts_with("https://") {
        return true;
    }
    if allow_loopback
        && (trimmed.starts_with("http://127.0.0.1") || trimmed.starts_with("http://localhost"))
    {
        return true;
    }
    false
}

fn has_custom_api_override() -> bool {
    std::env::var("PINTRANS_UPDATE_API_URL")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

pub fn sanitize_installer_filename(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(format!("Invalid installer filename: {name}"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.ends_with(".exe") && !lower.ends_with(".msi") {
        return Err(format!(
            "Unsupported installer format (expected .exe or .msi): {trimmed}"
        ));
    }
    Ok(trimmed.to_string())
}

pub async fn check_for_update_from_url(
    api_url: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Failed to initialize HTTP client: {e}"))?;

    let resp = client
        .get(api_url)
        .header("User-Agent", format!("PinTrans/{current_version}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "连接更新服务器超时，请检查网络或代理设置".to_string()
            } else {
                format!("无法连接更新服务器: {e}")
            }
        })?;

    let status = resp.status();
    if !status.is_success() {
        let rate_remaining = resp
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if (status.as_u16() == 403 || status.as_u16() == 429) && rate_remaining == "0" {
            return Err("GitHub API 请求频率已达上限，请稍后再试或直接打开发布页".to_string());
        }
        if status.as_u16() == 404 {
            return Err(
                "未找到已发布的在线版本（仓库可能尚未公开发布 Release）".to_string(),
            );
        }
        return Err(format!("更新服务器返回错误 HTTP {}", status.as_u16()));
    }

    let release: GitHubRelease = resp
        .json()
        .await
        .map_err(|e| format!("解析版本信息失败: {e}"))?;

    if release.draft || release.prerelease {
        return Err("最新 Release 为草稿或预发布版本，暂不推送".to_string());
    }

    let latest_version = normalize_version(&release.tag_name);
    if latest_version.is_empty() {
        return Err("发布信息缺少有效版本号".to_string());
    }

    let has_update = is_newer_version(current_version, &latest_version);
    let release_name = release
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("PinTrans {}", release.tag_name));
    let release_notes = release.body.unwrap_or_default().trim().to_string();
    let release_url = if release.html_url.trim().is_empty() {
        DEFAULT_RELEASES_PAGE_URL.to_string()
    } else {
        release.html_url
    };
    let installer = pick_windows_installer(&release.assets);

    Ok(UpdateCheckResult {
        current_version: normalize_version(current_version),
        latest_version,
        tag_name: release.tag_name,
        release_name,
        has_update,
        published_at: release.published_at,
        release_notes,
        release_url,
        asset_name: installer.map(|a| a.name.clone()),
        asset_size: installer.map(|a| a.size),
        download_url: installer.map(|a| a.browser_download_url.clone()),
        checked_at: now_unix_ms(),
    })
}

pub async fn check_for_update() -> Result<UpdateCheckResult, String> {
    let api_url = resolve_release_api_url();
    let current = current_app_version();
    check_for_update_from_url(&api_url, &current).await
}

pub fn updates_temp_dir() -> PathBuf {
    std::env::temp_dir().join("PinTrans-Updates")
}

pub async fn download_installer_to_dir(
    download_url: &str,
    asset_name: &str,
    expected_size: Option<u64>,
    dest_dir: &PathBuf,
    allow_loopback: bool,
    mut on_progress: impl FnMut(UpdateDownloadProgress),
) -> Result<(PathBuf, String), String> {
    if !is_allowed_download_url(download_url, allow_loopback) {
        return Err("非法的安装包下载地址（仅支持 HTTPS）".to_string());
    }
    let clean_name = sanitize_installer_filename(asset_name)?;
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;

    let final_path = dest_dir.join(&clean_name);
    let part_path = dest_dir.join(format!("{clean_name}.part"));
    let _ = std::fs::remove_file(&part_path);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("初始化下载客户端失败: {e}"))?;

    let resp = client
        .get(download_url)
        .header("User-Agent", format!("PinTrans/{}", current_app_version()))
        .send()
        .await
        .map_err(|e| format!("下载安装包请求失败: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("下载服务器返回 HTTP {}", resp.status().as_u16()));
    }

    let content_len = resp.content_length();
    let total = content_len.or(expected_size).unwrap_or(0);
    let mut downloaded = 0u64;
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::create(&part_path)
        .map_err(|e| format!("无法创建安装包缓存文件: {e}"))?;
    let mut stream = resp.bytes_stream();
    let mut last_pct = 0u8;

    on_progress(UpdateDownloadProgress {
        percent: 0,
        downloaded_bytes: 0,
        total_bytes: total,
        status: "downloading".to_string(),
        error: None,
    });

    while let Some(chunk) = stream.next().await {
        let bytes = match chunk {
            Ok(b) => b,
            Err(e) => {
                drop(file);
                let _ = std::fs::remove_file(&part_path);
                return Err(format!("下载流中断: {e}"));
            }
        };
        hasher.update(&bytes);
        if let Err(e) = std::io::Write::write_all(&mut file, &bytes) {
            drop(file);
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("写入安装包失败: {e}"));
        }
        downloaded += bytes.len() as u64;

        let pct = if total > 0 {
            ((downloaded * 100) / total).min(99) as u8
        } else {
            50
        };

        if pct != last_pct {
            last_pct = pct;
            on_progress(UpdateDownloadProgress {
                percent: pct,
                downloaded_bytes: downloaded,
                total_bytes: total,
                status: "downloading".to_string(),
                error: None,
            });
        }
    }

    drop(file);

    on_progress(UpdateDownloadProgress {
        percent: 99,
        downloaded_bytes: downloaded,
        total_bytes: total.max(downloaded),
        status: "verifying".to_string(),
        error: None,
    });

    if downloaded == 0 {
        let _ = std::fs::remove_file(&part_path);
        return Err("下载的安装包为空".to_string());
    }
    if let Some(exp) = expected_size.filter(|&s| s > 0) {
        if downloaded != exp {
            let _ = std::fs::remove_file(&part_path);
            return Err(format!(
                "安装包大小校验失败（预期 {exp} 字节，实际 {downloaded} 字节）"
            ));
        }
    } else if let Some(cl) = content_len.filter(|&s| s > 0) {
        if downloaded != cl {
            let _ = std::fs::remove_file(&part_path);
            return Err(format!(
                "安装包下载不完整（预期 {cl} 字节，实际 {downloaded} 字节）"
            ));
        }
    }

    let _ = std::fs::remove_file(&final_path);
    std::fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&part_path);
        format!("保存安装包失败: {e}")
    })?;

    let sha256 = hex::encode(hasher.finalize());
    Ok((final_path, sha256))
}

struct DownloadGuard<'a> {
    flag: &'a std::sync::atomic::AtomicBool,
}

impl Drop for DownloadGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, AtomicOrdering::SeqCst);
    }
}

pub async fn download_and_install(
    app: &AppHandle,
    download_url: String,
    asset_name: String,
    expected_size: Option<u64>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    if state
        .update_downloading
        .compare_exchange(false, true, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
        .is_err()
    {
        return Err("已有更新正在下载中".to_string());
    }
    let _guard = DownloadGuard {
        flag: &state.update_downloading,
    };

    let dest_dir = updates_temp_dir();
    let app_for_emit = app.clone();
    let result = download_installer_to_dir(
        &download_url,
        &asset_name,
        expected_size,
        &dest_dir,
        has_custom_api_override(),
        move |progress| {
            let _ = app_for_emit.emit("update:download-progress", progress);
        },
    )
    .await;

    let (installer_path, _sha256) = match result {
        Ok(ok) => ok,
        Err(err) => {
            let _ = app.emit(
                "update:download-progress",
                UpdateDownloadProgress {
                    percent: 0,
                    downloaded_bytes: 0,
                    total_bytes: expected_size.unwrap_or(0),
                    status: "error".to_string(),
                    error: Some(err.clone()),
                },
            );
            return Err(err);
        }
    };

    let _ = app.emit(
        "update:download-progress",
        UpdateDownloadProgress {
            percent: 100,
            downloaded_bytes: expected_size.unwrap_or(0),
            total_bytes: expected_size.unwrap_or(0),
            status: "launching".to_string(),
            error: None,
        },
    );

    launch_installer(&installer_path)?;

    // Let the launching status reach the UI before cleanly releasing PinTrans.exe for NSIS overwrite
    let app_to_quit = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(450)).await;
        crate::window_mgr::quit_cleanly(&app_to_quit);
    });

    Ok(())
}

fn launch_installer(installer_path: &PathBuf) -> Result<(), String> {
    let lower = installer_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    #[cfg(windows)]
    {
        if lower.ends_with(".msi") {
            std::process::Command::new("msiexec")
                .arg("/i")
                .arg(installer_path)
                .spawn()
                .map_err(|e| format!("启动 MSI 安装程序失败: {e}"))?;
        } else {
            std::process::Command::new(installer_path)
                .spawn()
                .map_err(|e| format!("启动安装程序失败: {e}"))?;
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = lower;
        Err("Installer launch is only supported on Windows".to_string())
    }
}

pub fn open_external_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("仅支持打开合法的 http/https 链接".to_string());
    }

    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg(trimmed)
            .spawn()
            .map_err(|e| format!("无法打开外部浏览器: {e}"))?;
        Ok(())
    }

    #[cfg(not(windows))]
    {
        Err("External URL opening is only implemented on Windows".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn test_version_parsing_and_comparison() {
        assert!(is_newer_version("0.1.1", "v0.1.2"));
        assert!(is_newer_version("0.1.1", "0.2.0"));
        assert!(is_newer_version("0.2.0", "0.10.0"));
        assert!(is_newer_version("0.2.0-beta.1", "0.2.0"));
        assert!(is_newer_version("0.2.0-alpha.2", "0.2.0-beta.1"));
        assert!(is_newer_version("0.2.0-beta.2", "0.2.0-beta.10"));

        assert!(!is_newer_version("0.1.1", "v0.1.1"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.2.0", "0.2.0-rc.1"));
        assert!(!is_newer_version("1.0.0", "v0.9.9"));
    }

    #[test]
    fn test_pick_windows_installer_priority() {
        let assets = vec![
            GitHubAsset {
                name: "PinTrans_0.2.0_x64.msi".into(),
                size: 100,
                browser_download_url: "https://example.com/msi".into(),
            },
            GitHubAsset {
                name: "PinTrans_0.2.0_portable.zip".into(),
                size: 200,
                browser_download_url: "https://example.com/zip".into(),
            },
            GitHubAsset {
                name: "PinTrans_0.2.0_x64-setup.exe".into(),
                size: 300,
                browser_download_url: "https://example.com/setup.exe".into(),
            },
        ];
        let picked = pick_windows_installer(&assets).expect("should pick setup exe");
        assert_eq!(picked.name, "PinTrans_0.2.0_x64-setup.exe");
    }

    #[test]
    fn test_sanitize_installer_filename_rejects_traversal_and_bad_ext() {
        assert_eq!(
            sanitize_installer_filename("PinTrans_0.2.0_x64-setup.exe").unwrap(),
            "PinTrans_0.2.0_x64-setup.exe"
        );
        assert!(sanitize_installer_filename("../evil.exe").is_err());
        assert!(sanitize_installer_filename("script.ps1").is_err());
        assert!(sanitize_installer_filename("").is_err());
    }

    fn spawn_mock_http_server(
        status_line: &'static str,
        headers: &'static str,
        body: Vec<u8>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut socket, _)) = listener.accept() {
                let mut req_buf = [0u8; 2048];
                let _ = socket.read(&mut req_buf);
                let head = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes());
                let _ = socket.write_all(&body);
                let _ = socket.flush();
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn test_check_for_update_success_and_negative_cases() {
        // 1. Newer release with NSIS asset & release notes
        let payload = serde_json::json!({
            "tag_name": "v0.2.0",
            "name": "PinTrans v0.2.0",
            "body": "### 新功能 / Features\n- 增加在线检测升级功能\n- 显示更新内容与版本号",
            "html_url": "https://github.com/Yuke08/PinTrans/releases/tag/v0.2.0",
            "published_at": "2026-12-17T08:00:00Z",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "PinTrans_0.2.0_x64-setup.exe",
                    "size": 18432000,
                    "browser_download_url": "https://github.com/Yuke08/PinTrans/releases/download/v0.2.0/PinTrans_0.2.0_x64-setup.exe"
                }
            ]
        })
        .to_string();

        let url = spawn_mock_http_server(
            "200 OK",
            "Content-Type: application/json\r\n",
            payload.into_bytes(),
        );
        let res = check_for_update_from_url(&url, "0.1.1")
            .await
            .expect("check should succeed");
        assert!(res.has_update);
        assert_eq!(res.current_version, "0.1.1");
        assert_eq!(res.latest_version, "0.2.0");
        assert_eq!(res.tag_name, "v0.2.0");
        assert_eq!(res.asset_name.as_deref(), Some("PinTrans_0.2.0_x64-setup.exe"));
        assert_eq!(res.asset_size, Some(18432000));
        assert!(res.release_notes.contains("增加在线检测升级功能"));

        // 2. Same version -> has_update = false
        let url_same = spawn_mock_http_server(
            "200 OK",
            "Content-Type: application/json\r\n",
            serde_json::json!({
                "tag_name": "v0.1.1",
                "name": "PinTrans v0.1.1",
                "body": "Current release",
                "html_url": "https://github.com/Yuke08/PinTrans/releases/tag/v0.1.1",
                "published_at": "2026-12-10T08:00:00Z",
                "assets": []
            })
            .to_string()
            .into_bytes(),
        );
        let res_same = check_for_update_from_url(&url_same, "0.1.1")
            .await
            .expect("same version check should succeed");
        assert!(!res_same.has_update);

        // 3. 404 Not Found -> friendly error
        let url_404 = spawn_mock_http_server(
            "404 Not Found",
            "Content-Type: application/json\r\n",
            br#"{"message":"Not Found"}"#.to_vec(),
        );
        let err_404 = check_for_update_from_url(&url_404, "0.1.1")
            .await
            .expect_err("404 should fail");
        assert!(err_404.contains("未找到已发布的在线版本"));

        // 4. 403 Rate limit -> friendly error
        let url_403 = spawn_mock_http_server(
            "403 Forbidden",
            "Content-Type: application/json\r\nX-RateLimit-Remaining: 0\r\n",
            br#"{"message":"API rate limit exceeded"}"#.to_vec(),
        );
        let err_403 = check_for_update_from_url(&url_403, "0.1.1")
            .await
            .expect_err("403 rate limit should fail");
        assert!(err_403.contains("频率已达上限"));
    }

    #[tokio::test]
    async fn test_download_installer_streaming_and_size_verification() {
        let fake_exe = vec![b'M', b'Z', 0x90, 0x00, 0x03, 0x00, 0x00, 0x00];
        let url = spawn_mock_http_server(
            "200 OK",
            "Content-Type: application/octet-stream\r\n",
            fake_exe.clone(),
        );

        let tmp_dir = std::env::temp_dir().join(format!("pintrans_upd_test_{}", uuid::Uuid::new_v4()));
        let mut statuses = Vec::new();
        let (saved_path, sha) = download_installer_to_dir(
            &url,
            "PinTrans_0.2.0_x64-setup.exe",
            Some(fake_exe.len() as u64),
            &tmp_dir,
            true,
            |p| statuses.push(p.status),
        )
        .await
        .expect("installer download should succeed");

        assert!(saved_path.exists());
        assert_eq!(std::fs::read(&saved_path).unwrap(), fake_exe);
        assert_eq!(sha.len(), 64);
        assert!(statuses.contains(&"downloading".to_string()));
        assert!(statuses.contains(&"verifying".to_string()));

        // Negative case: plain HTTP rejected when allow_loopback is false
        let err_http = download_installer_to_dir(
            &url,
            "PinTrans_0.2.0_x64-setup.exe",
            None,
            &tmp_dir,
            false,
            |_| {},
        )
        .await
        .expect_err("non-https must be rejected by default");
        assert!(err_http.contains("仅支持 HTTPS"));

        // Negative case: expected size mismatch cleans up .part file and errors
        let url_bad_size = spawn_mock_http_server(
            "200 OK",
            "Content-Type: application/octet-stream\r\n",
            fake_exe.clone(),
        );
        let err = download_installer_to_dir(
            &url_bad_size,
            "PinTrans_0.2.0_bad-setup.exe",
            Some(999999),
            &tmp_dir,
            true,
            |_| {},
        )
        .await
        .expect_err("size mismatch must fail");
        assert!(err.contains("大小校验失败"));
        assert!(!tmp_dir.join("PinTrans_0.2.0_bad-setup.exe.part").exists());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_settings_backward_compatibility_without_auto_check_update() {
        // Simulates existing user settings.json saved before autoCheckUpdate was introduced
        let legacy_json = r#"{
            "theme": "light",
            "language": "en-US",
            "autostart": true,
            "smartWindowDetect": true,
            "showMagnifier": false,
            "shortcuts": {
                "capture": "F2",
                "captureTranslate": "Alt+F2",
                "captureOcr": "Ctrl+Shift+O"
            },
            "ocrEngine": "paddle",
            "translateProvider": "free",
            "llmPreset": "deepseek",
            "llmBaseUrl": "https://api.deepseek.com/v1",
            "llmModel": "deepseek-chat",
            "classicProvider": "deepl"
        }"#;
        let parsed: crate::state::AppSettings =
            serde_json::from_str(legacy_json).expect("legacy settings.json must deserialize cleanly");
        assert!(parsed.auto_check_update);
        assert_eq!(parsed.theme, "light");
        assert_eq!(parsed.shortcuts.capture, "F2");
    }
}
