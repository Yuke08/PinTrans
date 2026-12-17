pub mod classic;
pub mod free;
pub mod llm;

use crate::layout::{detect_text_language, is_likely_code_line, OcrResult};
use crate::state::AppSettings;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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

/// Returns true if a paragraph contains no natural-language words (pure numbers/symbols/code)
/// and should stay untouched in-place rather than being translated/distorted.
fn should_keep_verbatim(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if is_likely_code_line(trimmed) {
        return true;
    }
    let has_letters_or_cjk = trimmed.chars().any(|c| {
        let cp = c as u32;
        c.is_ascii_alphabetic()
            || (0x4E00..=0x9FFF).contains(&cp)
            || (0x3040..=0x30FF).contains(&cp)
            || (0xAC00..=0xD7AF).contains(&cp)
    });
    !has_letters_or_cjk
}

pub async fn translate_ocr_result(
    ocr: OcrResult,
    requested_target: &str,
    settings: &AppSettings,
) -> Result<InPlaceTranslateResult, String> {
    let start = Instant::now();
    let default_target = resolve_target_lang(&ocr.detected_lang, requested_target);

    if ocr.paragraphs.is_empty() {
        return Ok(InPlaceTranslateResult {
            image_width: ocr.image_width,
            image_height: ocr.image_height,
            source_lang: ocr.detected_lang.clone(),
            target_lang: default_target,
            provider_used: "None".to_string(),
            elapsed_ms: 0,
            ocr,
            blocks: Vec::new(),
        });
    }

    let is_auto = requested_target == "auto" || requested_target.is_empty();
    let mut final_translations: Vec<String> = ocr.paragraphs.iter().map(|p| p.text.clone()).collect();

    // Group paragraphs by resolved (source_lang, target_lang) so mixed Chinese + English
    // selections translate EVERY paragraph in its proper direction in parallel!
    let mut buckets: BTreeMap<String, (String, Vec<usize>, Vec<String>)> = BTreeMap::new();
    let mut distinct_src_langs: Vec<String> = Vec::new();

    for (idx, p) in ocr.paragraphs.iter().enumerate() {
        if should_keep_verbatim(&p.text) {
            continue;
        }
        let para_src = if is_auto {
            detect_text_language(&p.text)
        } else {
            ocr.detected_lang.clone()
        };
        let para_tgt = resolve_target_lang(&para_src, requested_target);

        if !distinct_src_langs.contains(&para_src) {
            distinct_src_langs.push(para_src.clone());
        }

        let entry = buckets
            .entry(para_tgt)
            .or_insert_with(|| (para_src, Vec::new(), Vec::new()));
        entry.1.push(idx);
        entry.2.push(p.text.clone());
    }

    let mut provider_used = "None".to_string();
    let distinct_targets: Vec<String> = buckets.keys().cloned().collect();

    if !buckets.is_empty() {
        let mut futures = Vec::with_capacity(buckets.len());
        for (tgt, (src, indices, texts)) in buckets {
            let settings_ref = settings;
            futures.push(async move {
                let (translated, prov, _ms) =
                    translate_texts(&texts, &src, &tgt, settings_ref).await?;
                Ok::<(Vec<usize>, Vec<String>, String), String>((indices, translated, prov))
            });
        }

        let results = futures_util::future::try_join_all(futures).await?;
        for (indices, translated, prov) in results {
            provider_used = prov;
            for (idx, tr) in indices.into_iter().zip(translated.into_iter()) {
                if !tr.trim().is_empty() {
                    final_translations[idx] = tr;
                }
            }
        }
    }

    let summary_source = if is_auto && distinct_src_langs.len() > 1 {
        "mixed".to_string()
    } else {
        distinct_src_langs
            .into_iter()
            .next()
            .unwrap_or_else(|| ocr.detected_lang.clone())
    };
    let summary_target = if distinct_targets.len() > 1 {
        distinct_targets.join(" / ")
    } else {
        distinct_targets
            .into_iter()
            .next()
            .unwrap_or(default_target)
    };

    let blocks = ocr
        .paragraphs
        .iter()
        .zip(final_translations.into_iter())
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
        source_lang: summary_source,
        target_lang: summary_target,
        provider_used,
        elapsed_ms: start.elapsed().as_millis() as u64,
        ocr,
        blocks,
    })
}
