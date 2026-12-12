pub mod classic;
pub mod free;
pub mod llm;

use crate::layout::OcrResult;
use crate::state::AppSettings;
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslatedParagraph {
    pub id: String,
    pub original: String,
    pub translated: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub avg_line_height: f32,
    pub bg_color: [u8; 3],
    pub fg_color: [u8; 3],
    pub is_complex_bg: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InPlaceTranslateResult {
    pub image_width: u32,
    pub image_height: u32,
    pub source_lang: String,
    pub target_lang: String,
    pub provider_used: String,
    pub elapsed_ms: u64,
    pub ocr: OcrResult,
    pub blocks: Vec<TranslatedParagraph>,
}

/// Auto language routing policy from handoff spec:
/// Non-Chinese -> Simplified Chinese ("zh-CN"); Chinese -> English ("en").
pub fn resolve_target_lang(detected_lang: &str, requested_target: &str) -> String {
    if requested_target != "auto" && !requested_target.is_empty() {
        return requested_target.to_string();
    }
    if detected_lang == "zh" {
        "en".to_string()
    } else {
        "zh-CN".to_string()
    }
}

pub async fn translate_texts(
    texts: &[String],
    source_lang: &str,
    target_lang: &str,
    settings: &AppSettings,
) -> Result<(Vec<String>, String, u64), String> {
    let start = Instant::now();
    let (translations, provider_used) = match settings.translate_provider.as_str() {
        "llm" => {
            llm::translate_batch_llm(
                texts,
                target_lang,
                &settings.llm_base_url,
                &settings.llm_model,
                &settings.llm_system_prompt,
            )
            .await?
        }
        "classic" => {
            classic::translate_batch_classic(&settings.classic_provider, texts, target_lang).await?
        }
        _ => free::translate_batch_free(texts, source_lang, target_lang).await?,
    };
    Ok((translations, provider_used, start.elapsed().as_millis() as u64))
}

pub async fn translate_ocr_result(
    ocr: OcrResult,
    requested_target: &str,
    settings: &AppSettings,
) -> Result<InPlaceTranslateResult, String> {
    let target_lang = resolve_target_lang(&ocr.detected_lang, requested_target);
    let source_texts: Vec<String> = ocr.paragraphs.iter().map(|p| p.text.clone()).collect();

    if source_texts.is_empty() {
        return Ok(InPlaceTranslateResult {
            image_width: ocr.image_width,
            image_height: ocr.image_height,
            source_lang: ocr.detected_lang.clone(),
            target_lang,
            provider_used: "None".to_string(),
            elapsed_ms: 0,
            ocr,
            blocks: Vec::new(),
        });
    }

    let (translations, provider_used, elapsed_ms) =
        translate_texts(&source_texts, &ocr.detected_lang, &target_lang, settings).await?;

    let blocks = ocr
        .paragraphs
        .iter()
        .zip(translations.into_iter())
        .map(|(p, tr)| TranslatedParagraph {
            id: p.id.clone(),
            original: p.text.clone(),
            translated: tr,
            x: p.bbox.x,
            y: p.bbox.y,
            width: p.bbox.width,
            height: p.bbox.height,
            avg_line_height: p.avg_line_height,
            bg_color: p.bg_color,
            fg_color: p.fg_color,
            is_complex_bg: p.is_complex_bg,
        })
        .collect();

    Ok(InPlaceTranslateResult {
        image_width: ocr.image_width,
        image_height: ocr.image_height,
        source_lang: ocr.detected_lang.clone(),
        target_lang,
        provider_used,
        elapsed_ms,
        ocr,
        blocks,
    })
}
