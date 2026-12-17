pub mod paddle;
pub mod wechat;

use crate::layout::OcrResult;
use paddle::PaddleOcrProvider;
use std::path::PathBuf;
use wechat::WeChatOcrStatus;

pub trait OcrProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn recognize(&self, png_bytes: &[u8], lang_model: &str) -> Result<OcrResult, String>;
}

pub struct OcrService {
    paddle: PaddleOcrProvider,
}

impl OcrService {
    pub fn new(resource_dir: PathBuf) -> Self {
        Self {
            paddle: PaddleOcrProvider::new(resource_dir),
        }
    }

    pub fn detect_wechat(&self) -> WeChatOcrStatus {
        wechat::detect_local_wechat_ocr()
    }

    /// Runs OCR with automatic transparent fallback to built-in offline PaddleOCR
    /// whenever optional WeChatOCR is unavailable or unsupported.
    pub fn recognize(
        &self,
        png_bytes: &[u8],
        preferred_engine: &str,
        lang_model: &str,
    ) -> Result<OcrResult, String> {
        let mut fallback_notice = None;

        if preferred_engine == "wechat" {
            let status = self.detect_wechat();
            if !status.detected {
                fallback_notice = Some(
                    "WeChatOCR 不可用（未检测到组件），已降级为 PaddleOCR".to_string(),
                );
            } else {
                // WeChat C ABI bridge is not yet active; explicitly inform the user of fallback to PaddleOCR
                fallback_notice = Some(format!(
                    "已探测到 {}，但 WeChatOCR 运行桥暂不可用，已降级为内置 PaddleOCR",
                    status.version.unwrap_or_else(|| "WeChatOCR".to_string())
                ));
            }
        }

        let mut res = self.paddle.recognize(png_bytes, lang_model)?;
        res.fallback_notice = fallback_notice;
        Ok(res)
    }
}
