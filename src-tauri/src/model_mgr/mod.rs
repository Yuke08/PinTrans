use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tauri::{AppHandle, Emitter};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrModelInfo {
    pub id: String,
    pub name: String,
    pub filename: String,
    pub size_label: String,
    pub built_in: bool,
    pub installed: bool,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadProgress {
    pub model_id: String,
    pub percent: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub status: String, // "downloading" | "verifying" | "done" | "error"
    pub error: Option<String>,
}

pub fn user_models_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("PinTrans").join("models"))
}

pub fn list_models(resource_dir: &PathBuf) -> Vec<OcrModelInfo> {
    let user_dir = user_models_dir();
    let ch_ready = [
        resource_dir
            .join("resources")
            .join("models")
            .join("ch_PP-OCRv4_rec_infer.onnx"),
        PathBuf::from("src-tauri")
            .join("resources")
            .join("models")
            .join("ch_PP-OCRv4_rec_infer.onnx"),
        PathBuf::from("resources")
            .join("models")
            .join("ch_PP-OCRv4_rec_infer.onnx"),
    ]
    .iter()
    .any(|p| p.exists());

    let check_user = |fname: &str| -> bool {
        user_dir
            .as_ref()
            .map(|d| d.join(fname).exists())
            .unwrap_or(false)
    };

    vec![
        OcrModelInfo {
            id: "ch".to_string(),
            name: "中英通用模型 (ch_PP-OCRv4 Mobile)".to_string(),
            filename: "ch_PP-OCRv4_rec_infer.onnx".to_string(),
            size_label: "14.9 MB (Det + Rec)".to_string(),
            built_in: true,
            installed: ch_ready,
            sha256: None,
        },
        OcrModelInfo {
            id: "ja".to_string(),
            name: "日语识别模型 (japan_PP-OCRv3)".to_string(),
            filename: "japan_PP-OCRv3_rec_infer.onnx".to_string(),
            size_label: "8.6 MB".to_string(),
            built_in: false,
            installed: check_user("japan_PP-OCRv3_rec_infer.onnx"),
            sha256: None,
        },
        OcrModelInfo {
            id: "ko".to_string(),
            name: "韩语识别模型 (korean_PP-OCRv3)".to_string(),
            filename: "korean_PP-OCRv3_rec_infer.onnx".to_string(),
            size_label: "7.9 MB".to_string(),
            built_in: false,
            installed: check_user("korean_PP-OCRv3_rec_infer.onnx"),
            sha256: None,
        },
    ]
}

pub async fn download_model(
    app: &AppHandle,
    model_id: &str,
    mirror: &str,
) -> Result<String, String> {
    let (filename, repo_path) = match model_id {
        "ja" => (
            "japan_PP-OCRv3_rec_infer.onnx",
            "breezedeus/cnocr-ppocr-japan_PP-OCRv3/resolve/main/japan_PP-OCRv3_rec_infer.onnx",
        ),
        "ko" => (
            "korean_PP-OCRv3_rec_infer.onnx",
            "breezedeus/cnocr-ppocr-korean_PP-OCRv3/resolve/main/korean_PP-OCRv3_rec_infer.onnx",
        ),
        _ => return Err(format!("Unsupported downloadable model id: {model_id}")),
    };

    let host = if mirror == "huggingface" {
        "https://huggingface.co"
    } else {
        "https://hf-mirror.com"
    };
    let url = format!("{host}/{repo_path}");

    let dir = user_models_dir().ok_or_else(|| "Unable to locate %APPDATA%".to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let final_path = dir.join(filename);
    let part_path = dir.join(format!("{filename}.part"));

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())?;

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Download request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Model server returned HTTP {}", resp.status()));
    }

    let total = resp.content_length().unwrap_or(0);
    let mut downloaded = 0u64;
    let mut hasher = Sha256::new();
    let mut buf = Vec::with_capacity(total as usize);
    let mut stream = resp.bytes_stream();
    let mut last_pct = 0u8;

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| format!("Stream read failed: {e}"))?;
        hasher.update(&bytes);
        buf.extend_from_slice(&bytes);
        downloaded += bytes.len() as u64;

        let pct = if total > 0 {
            ((downloaded * 100) / total).min(99) as u8
        } else {
            50
        };

        if pct != last_pct {
            last_pct = pct;
            let _ = app.emit(
                "model:download-progress",
                ModelDownloadProgress {
                    model_id: model_id.to_string(),
                    percent: pct,
                    downloaded_bytes: downloaded,
                    total_bytes: total,
                    status: "downloading".to_string(),
                    error: None,
                },
            );
        }
    }

    if buf.len() < 100_000 {
        return Err("Downloaded model file is unexpectedly small or corrupted".to_string());
    }

    let sha256 = hex::encode(hasher.finalize());
    std::fs::write(&part_path, &buf).map_err(|e| e.to_string())?;
    std::fs::rename(&part_path, &final_path).map_err(|e| e.to_string())?;

    let _ = app.emit(
        "model:download-progress",
        ModelDownloadProgress {
            model_id: model_id.to_string(),
            percent: 100,
            downloaded_bytes: downloaded,
            total_bytes: downloaded,
            status: "done".to_string(),
            error: None,
        },
    );

    Ok(sha256)
}

pub fn delete_model(model_id: &str) -> Result<(), String> {
    let filename = match model_id {
        "ja" => "japan_PP-OCRv3_rec_infer.onnx",
        "ko" => "korean_PP-OCRv3_rec_infer.onnx",
        _ => return Err("Built-in model cannot be removed".to_string()),
    };
    if let Some(dir) = user_models_dir() {
        let p = dir.join(filename);
        if p.exists() {
            std::fs::remove_file(p).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
