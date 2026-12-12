use crate::system::dpapi;
use serde_json::{json, Value};
use std::time::Duration;

fn lang_display_name(code: &str) -> &str {
    match code {
        "zh-CN" | "zh" => "Simplified Chinese (简体中文)",
        "zh-TW" => "Traditional Chinese (繁體中文)",
        "en" | "en-US" => "English",
        "ja" => "Japanese (日本語)",
        "ko" => "Korean (한국어)",
        other => other,
    }
}

pub async fn translate_batch_llm(
    texts: &[String],
    target_lang: &str,
    base_url: &str,
    model: &str,
    custom_prompt: &str,
) -> Result<(Vec<String>, String), String> {
    if texts.is_empty() {
        return Ok((Vec::new(), model.to_string()));
    }

    let api_key = dpapi::get_secret("llm_api_key").unwrap_or_default();
    let is_local = base_url.contains("127.0.0.1") || base_url.contains("localhost");
    if api_key.is_empty() && !is_local {
        return Err("未配置大模型 API Key（请在「设置 → 翻译服务」中安全保存）".to_string());
    }

    let endpoint = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let target_name = lang_display_name(target_lang);

    let sys_prompt = if custom_prompt.trim().is_empty() {
        format!(
            "You are a concise, accurate UI and document translator. Translate every string in the user's JSON array into {target_name}. Preserve technical terms, code identifiers, and conciseness so text fits neatly in its original screenshot box. Return ONLY a valid JSON array of strings with the exact same length and order. Do not add markdown fences or explanations."
        )
    } else {
        format!(
            "{}\n\nTarget language: {target_name}. Input is a JSON array of strings; output ONLY a valid JSON array of translated strings with the exact same length.",
            custom_prompt.trim()
        )
    };

    let user_payload = serde_json::to_string(texts).map_err(|e| e.to_string())?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;

    let mut req = client.post(&endpoint).json(&json!({
        "model": model,
        "temperature": 0.15,
        "messages": [
            { "role": "system", "content": sys_prompt },
            { "role": "user", "content": user_payload }
        ]
    }));

    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("LLM 请求失败: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        let preview: String = err_body.chars().take(200).collect();
        return Err(format!("LLM 接口返回 HTTP {status}: {preview}"));
    }

    let json_resp: Value = resp
        .json()
        .await
        .map_err(|e| format!("LLM 响应解析失败: {e}"))?;

    let content = json_resp["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| "LLM 返回内容为空".to_string())?;

    let parsed = parse_json_string_array(content, texts.len())?;
    Ok((parsed, format!("LLM · {model}")))
}

fn parse_json_string_array(raw: &str, expected: usize) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();

    // Direct JSON array parse
    if let Ok(arr) = serde_json::from_str::<Vec<String>>(stripped) {
        if arr.len() == expected {
            return Ok(arr);
        }
    }

    // Try extracting substring between first '[' and last ']'
    if let (Some(start), Some(end)) = (stripped.find('['), stripped.rfind(']')) {
        if end > start {
            if let Ok(arr) = serde_json::from_str::<Vec<String>>(&stripped[start..=end]) {
                if arr.len() == expected {
                    return Ok(arr);
                }
            }
        }
    }

    // Line-by-line fallback if model returned newline-separated lines
    let lines: Vec<String> = stripped
        .lines()
        .map(|l| l.trim().trim_matches('"').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() == expected {
        return Ok(lines);
    }

    let preview: String = stripped.chars().take(160).collect();
    Err(format!(
        "LLM 返回格式与段落数不匹配 (期望 {expected} 项): {preview}"
    ))
}
