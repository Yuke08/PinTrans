use futures_util::stream::{self, StreamExt};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

struct BingSession {
    ig: String,
    key: String,
    token: String,
    fetched_at: Instant,
}

static BING_CACHE: OnceLock<Mutex<Option<BingSession>>> = OnceLock::new();
static SHARED_HTTP: OnceLock<reqwest::Client> = OnceLock::new();

fn shared_http_client() -> Result<&'static reqwest::Client, String> {
    if let Some(c) = SHARED_HTTP.get() {
        return Ok(c);
    }
    let built = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .pool_idle_timeout(Duration::from_secs(90))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .build()
        .map_err(|e| e.to_string())?;
    let _ = SHARED_HTTP.set(built);
    SHARED_HTTP
        .get()
        .ok_or_else(|| "Failed to initialize HTTP client".to_string())
}

fn map_bing_lang(target: &str) -> &str {
    match target {
        "zh-CN" | "zh" => "zh-Hans",
        "zh-TW" => "zh-Hant",
        "en" | "en-US" => "en",
        "ja" => "ja",
        "ko" => "ko",
        other => other,
    }
}

fn map_std_lang(target: &str) -> &str {
    match target {
        "zh-CN" | "zh" => "zh-CN",
        "zh-TW" => "zh-TW",
        "en" | "en-US" => "en",
        "ja" => "ja",
        "ko" => "ko",
        other => other,
    }
}

/// Zero-config built-in free translation channel with 3-tier automatic failover:
/// 1. Bing Translator (cn.bing.com/ttranslatev3) — works globally & in China
/// 2. MyMemory Neural Free API — zero-auth fallback
/// 3. Google Translate Lite — overseas / proxy fallback
pub async fn translate_batch_free(
    texts: &[String],
    source_lang: &str,
    target_lang: &str,
) -> Result<(Vec<String>, String), String> {
    if texts.is_empty() {
        return Ok((Vec::new(), "Bing 免费通道".to_string()));
    }

    let client = shared_http_client()?;

    if let Ok(res) = translate_bing_cn(client, texts, target_lang).await {
        return Ok((res, "Bing 免费通道".to_string()));
    }

    match translate_mymemory(client, texts, source_lang, target_lang).await {
        Ok(res) => Ok((res, "MyMemory 免费通道 (备用)".to_string())),
        Err(mm_err) => match translate_google_lite(client, texts, target_lang).await {
            Ok(res) => Ok((res, "Google 轻量通道 (备用)".to_string())),
            Err(g_err) => Err(format!(
                "免费通道主备均请求失败 (MyMemory: {mm_err} | Google: {g_err})"
            )),
        },
    }
}

async fn get_bing_session(client: &reqwest::Client) -> Result<(String, String, String), String> {
    let cache = BING_CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = cache.lock();
        if let Some(s) = guard.as_ref() {
            if s.fetched_at.elapsed() < Duration::from_secs(480) {
                return Ok((s.ig.clone(), s.key.clone(), s.token.clone()));
            }
        }
    }

    let html = client
        .get("https://cn.bing.com/translator")
        .send()
        .await
        .map_err(|e| format!("bing page failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("bing page status: {e}"))?
        .text()
        .await
        .map_err(|e| format!("bing page read: {e}"))?;

    let ig = extract_between(&html, "IG:\"", "\"")
        .ok_or_else(|| "Bing IG token not found".to_string())?;

    let helper_start = html
        .find("params_AbusePreventionHelper")
        .ok_or_else(|| "Bing helper params not found".to_string())?;
    let helper_slice = &html[helper_start..html.len().min(helper_start + 240)];
    let bracket_start = helper_slice
        .find('[')
        .ok_or_else(|| "Bing helper bracket not found".to_string())?;
    let inner = &helper_slice[bracket_start + 1..];
    let comma = inner
        .find(',')
        .ok_or_else(|| "Bing helper comma not found".to_string())?;
    let key = inner[..comma].trim().to_string();
    let token = extract_between(&inner[comma + 1..], "\"", "\"")
        .ok_or_else(|| "Bing helper token not found".to_string())?;

    *cache.lock() = Some(BingSession {
        ig: ig.clone(),
        key: key.clone(),
        token: token.clone(),
        fetched_at: Instant::now(),
    });

    Ok((ig, key, token))
}

fn extract_between(haystack: &str, start_pat: &str, end_pat: &str) -> Option<String> {
    let s = haystack.find(start_pat)? + start_pat.len();
    let rest = &haystack[s..];
    let e = rest.find(end_pat)?;
    Some(rest[..e].to_string())
}

async fn translate_bing_cn(
    client: &reqwest::Client,
    texts: &[String],
    target_lang: &str,
) -> Result<Vec<String>, String> {
    let (ig, key, token) = get_bing_session(client).await?;
    let to = map_bing_lang(target_lang);
    let url = format!(
        "https://cn.bing.com/ttranslatev3?isVertical=1&IG={ig}&IID=translator.5028.1"
    );

    // Join paragraphs with a rare numeric delimiter that Bing preserves reliably so 1 HTTP request translates all paragraphs
    const SEP: &str = "\n[||9876||]\n";
    let joined = texts.join(SEP);

    let resp: Value = client
        .post(&url)
        .header("Referer", "https://cn.bing.com/translator")
        .form(&[
            ("fromLang", "auto-detect"),
            ("text", joined.as_str()),
            ("to", to),
            ("token", token.as_str()),
            ("key", key.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("bing POST failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("bing HTTP status: {e}"))?
        .json()
        .await
        .map_err(|e| format!("bing JSON parse failed: {e}"))?;

    let translated_all = resp[0]["translations"][0]["text"]
        .as_str()
        .ok_or_else(|| "bing missing translation text".to_string())?;

    if texts.len() == 1 {
        return Ok(vec![translated_all.trim().to_string()]);
    }

    let parts: Vec<String> = split_bing_parts(translated_all);

    if parts.len() == texts.len() {
        Ok(parts)
    } else {
        // Fallback: translate concurrently (max 4 in-flight) instead of serially so 8-10 blocks stay fast
        let indexed: Vec<(usize, String)> = texts.iter().cloned().enumerate().collect();
        let mut results: Vec<(usize, String)> = stream::iter(indexed)
            .map(|(idx, t)| {
                let url_ref = url.as_str();
                let token_ref = token.as_str();
                let key_ref = key.as_str();
                async move {
                    let r: Value = client
                        .post(url_ref)
                        .header("Referer", "https://cn.bing.com/translator")
                        .form(&[
                            ("fromLang", "auto-detect"),
                            ("text", t.as_str()),
                            ("to", to),
                            ("token", token_ref),
                            ("key", key_ref),
                        ])
                        .send()
                        .await
                        .map_err(|e| e.to_string())?
                        .error_for_status()
                        .map_err(|e| e.to_string())?
                        .json()
                        .await
                        .map_err(|e| e.to_string())?;
                    let tr = r[0]["translations"][0]["text"]
                        .as_str()
                        .unwrap_or(&t)
                        .trim()
                        .to_string();
                    Ok::<(usize, String), String>((idx, tr))
                }
            })
            .buffer_unordered(4)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        results.sort_by_key(|(idx, _)| *idx);
        Ok(results.into_iter().map(|(_, tr)| tr).collect())
    }
}

/// Splits Bing's batch output tolerating occasional whitespace inserted around the delimiter.
fn split_bing_parts(raw: &str) -> Vec<String> {
    if raw.contains("[||9876||]") {
        return raw
            .split("[||9876||]")
            .map(|s| s.trim().to_string())
            .collect();
    }
    // Tolerate spaces injected inside the marker like "[ || 9876 || ]"
    let mut parts = Vec::new();
    let mut cur = String::new();
    for line in raw.lines() {
        let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        if compact == "[||9876||]" || compact == "【||9876||】" {
            parts.push(cur.trim().to_string());
            cur.clear();
        } else {
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(line);
        }
    }
    parts.push(cur.trim().to_string());
    parts
}

async fn translate_mymemory(
    client: &reqwest::Client,
    texts: &[String],
    source_lang: &str,
    target_lang: &str,
) -> Result<Vec<String>, String> {
    let tl = map_std_lang(target_lang);
    let sl = match source_lang {
        "zh" | "zh-CN" => "zh-CN",
        "ja" => "ja",
        "ko" => "ko",
        "en" | "en-US" => "en",
        _ => {
            if tl.starts_with("zh") {
                "en"
            } else {
                "zh-CN"
            }
        }
    };
    let langpair = format!("{sl}|{tl}");

    let mut out = Vec::with_capacity(texts.len());
    for text in texts {
        let resp: Value = client
            .get("https://api.mymemory.translated.net/get")
            .query(&[("q", text.as_str()), ("langpair", langpair.as_str())])
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("HTTP status: {e}"))?
            .json()
            .await
            .map_err(|e| format!("JSON parse failed: {e}"))?;

        let status = resp["responseStatus"]
            .as_u64()
            .or_else(|| resp["responseStatus"].as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(200);
        if status != 200 {
            return Err(format!("MyMemory status {status}"));
        }
        let translated = resp["responseData"]["translatedText"]
            .as_str()
            .unwrap_or(text)
            .trim()
            .to_string();
        out.push(translated);
    }
    Ok(out)
}

async fn translate_google_lite(
    client: &reqwest::Client,
    texts: &[String],
    target_lang: &str,
) -> Result<Vec<String>, String> {
    let tl = map_std_lang(target_lang);
    let mut out = Vec::with_capacity(texts.len());

    for text in texts {
        let resp: Value = client
            .get("https://translate.googleapis.com/translate_a/single")
            .query(&[
                ("client", "gtx"),
                ("sl", "auto"),
                ("tl", tl),
                ("dt", "t"),
                ("q", text.as_str()),
            ])
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("HTTP status: {e}"))?
            .json()
            .await
            .map_err(|e| format!("JSON parse failed: {e}"))?;

        let mut merged = String::new();
        if let Some(segs) = resp[0].as_array() {
            for seg in segs {
                if let Some(part) = seg[0].as_str() {
                    merged.push_str(part);
                }
            }
        }
        out.push(if merged.is_empty() {
            text.clone()
        } else {
            merged
        });
    }

    Ok(out)
}
