pub mod paddle;
pub mod wechat;
pub mod wechat_pb;

use crate::layout::OcrResult;
use paddle::PaddleOcrProvider;
use std::path::PathBuf;
use wechat::WeChatOcrStatus;

pub trait OcrProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn recognize(&self, png_bytes: &[u8], lang_model: &str) -> Result<OcrResult, String>;
}

pub struct OcrService {
    resource_dir: PathBuf,
    paddle: PaddleOcrProvider,
}

impl OcrService {
    pub fn new(resource_dir: PathBuf) -> Self {
        Self {
            paddle: PaddleOcrProvider::new(resource_dir.clone()),
            resource_dir,
        }
    }

    pub fn detect_wechat(&self) -> WeChatOcrStatus {
        wechat::detect_local_wechat_ocr(Some(&self.resource_dir))
    }

    pub fn shutdown(&self) {
        wechat::shutdown_wechat_worker();
    }

    /// Runs OCR using WeChatOCR when selected and installed, with automatic transparent fallback
    /// to built-in offline PaddleOCR whenever WeChatOCR is unavailable or errors out.
    pub fn recognize(
        &self,
        png_bytes: &[u8],
        preferred_engine: &str,
        lang_model: &str,
    ) -> Result<OcrResult, String> {
        let mut fallback_notice = None;

        if preferred_engine == "wechat" {
            match wechat::recognize_with_wechat(png_bytes, Some(&self.resource_dir)) {
                Ok(res) => return Ok(res),
                Err(err) => {
                    eprintln!("[PinTrans] WeChatOCR failed, falling back to PaddleOCR: {err}");
                    fallback_notice = Some(format!("WeChatOCR 暂不可用（{err}），已降级为内置 PaddleOCR"));
                }
            }
        }

        let mut res = self.paddle.recognize(png_bytes, lang_model)?;
        res.fallback_notice = fallback_notice;
        Ok(res)
    }
}
