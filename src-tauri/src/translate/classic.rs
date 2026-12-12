use crate::system::dpapi;
use hmac::{Hmac, Mac};
use md5::Md5;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

pub async fn translate_batch_classic(
    provider: &str,
    texts: &[String],
    target_lang: &str,
) -> Result<(Vec<String>, String), String> {
    if texts.is_empty() {
        return Ok((Vec::new(), provider.to_string()));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(16))
        .build()
        .map_err(|e| e.to_string())?;

    match provider {
        "deepl" => translate_deepl(&client, texts, target_lang).await,
        "baidu" => translate_baidu(&client, texts, target_lang).await,
        "tencent" => translate_tencent(&client, texts, target_lang).await,
        "youdao" => translate_youdao(&client, texts, target_lang).await,
        other => Err(format!("Unsupported classic translation provider: {other}")),
    }
}

async fn translate_deepl(
    client: &reqwest::Client,
    texts: &[String],
    target_lang: &str,
) -> Result<(Vec<String>, String), String> {
    let key = dpapi::get_secret("deepl_api_key")
        .ok_or_else(|| "未配置 DeepL API Key".to_string())?;
    let host = if key.ends_with(":fx") {
        "https://api-free.deepl.com/v2/translate"
    } else {
        "https://api.deepl.com/v2/translate"
    };
    let tl = match target_lang {
        "zh-CN" | "zh" => "ZH",
        "en" | "en-US" => "EN",
        "ja" => "JA",
        "ko" => "KO",
        other => other,
    };

    let resp: Value = client
        .post(host)
        .header("Authorization", format!("DeepL-Auth-Key {key}"))
        .json(&json!({ "text": texts, "target_lang": tl }))
        .send()
        .await
        .map_err(|e| format!("DeepL 请求失败: {e}"))?
        .error_for_status()
        .map_err(|e| format!("DeepL HTTP 错误: {e}"))?
        .json()
        .await
        .map_err(|e| format!("DeepL JSON 解析失败: {e}"))?;

    let arr = resp["translations"]
        .as_array()
        .ok_or_else(|| "DeepL 响应格式异常".to_string())?;
    let out = arr
        .iter()
        .map(|x| x["text"].as_str().unwrap_or("").to_string())
        .collect();
    Ok((out, "DeepL API".to_string()))
}

async fn translate_baidu(
    client: &reqwest::Client,
    texts: &[String],
    target_lang: &str,
) -> Result<(Vec<String>, String), String> {
    let app_id = dpapi::get_secret("baidu_app_id")
        .ok_or_else(|| "未配置百度翻译 App ID".to_string())?;
    let secret = dpapi::get_secret("baidu_secret_key")
        .ok_or_else(|| "未配置百度翻译密钥".to_string())?;

    let to = match target_lang {
        "zh-CN" | "zh" => "zh",
        "en" | "en-US" => "en",
        "ja" => "jp",
        "ko" => "kor",
        other => other,
    };

    let joined = texts.join("\n");
    let salt = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .to_string();

    let mut md5 = Md5::new();
    md5.update(format!("{app_id}{joined}{salt}{secret}"));
    let sign = hex::encode(md5.finalize());

    let resp: Value = client
        .post("https://fanyi-api.baidu.com/api/trans/vip/translate")
        .form(&[
            ("q", joined.as_str()),
            ("from", "auto"),
            ("to", to),
            ("appid", app_id.as_str()),
            ("salt", salt.as_str()),
            ("sign", sign.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("百度翻译请求失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("百度翻译解析失败: {e}"))?;

    if let Some(err_code) = resp["error_code"].as_str() {
        return Err(format!(
            "百度翻译错误 {err_code}: {}",
            resp["error_msg"].as_str().unwrap_or("")
        ));
    }

    let arr = resp["trans_result"]
        .as_array()
        .ok_or_else(|| "百度翻译响应缺少 trans_result".to_string())?;

    let mut out: Vec<String> = arr
        .iter()
        .map(|item| item["dst"].as_str().unwrap_or("").to_string())
        .collect();
    out.resize(texts.len(), String::new());
    Ok((out, "百度翻译".to_string()))
}

async fn translate_tencent(
    client: &reqwest::Client,
    texts: &[String],
    target_lang: &str,
) -> Result<(Vec<String>, String), String> {
    let secret_id = dpapi::get_secret("tencent_secret_id")
        .ok_or_else(|| "未配置腾讯翻译君 SecretId".to_string())?;
    let secret_key = dpapi::get_secret("tencent_secret_key")
        .ok_or_else(|| "未配置腾讯翻译君 SecretKey".to_string())?;

    let target = match target_lang {
        "zh-CN" | "zh" => "zh",
        "en" | "en-US" => "en",
        "ja" => "ja",
        "ko" => "ko",
        other => other,
    };

    let payload = serde_json::to_string(&json!({
        "Source": "auto",
        "Target": target,
        "ProjectId": 0,
        "SourceTextList": texts,
    }))
    .map_err(|e| e.to_string())?;

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let date = utc_date_ymd(timestamp);
    let service = "tmt";
    let host = "tmt.tencentcloudapi.com";
    let hashed_payload = hex::encode(Sha256::digest(payload.as_bytes()));
    let canonical_headers = format!("content-type:application/json; charset=utf-8\nhost:{host}\n");
    let signed_headers = "content-type;host";
    let canonical_req = format!(
        "POST\n/\n\n{canonical_headers}\n{signed_headers}\n{hashed_payload}"
    );
    let credential_scope = format!("{date}/{service}/tc3_request");
    let hashed_canonical = hex::encode(Sha256::digest(canonical_req.as_bytes()));
    let string_to_sign =
        format!("TC3-HMAC-SHA256\n{timestamp}\n{credential_scope}\n{hashed_canonical}");

    let k_date = hmac_sha256(format!("TC3{secret_key}").as_bytes(), date.as_bytes());
    let k_service = hmac_sha256(&k_date, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"tc3_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "TC3-HMAC-SHA256 Credential={secret_id}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );

    let resp: Value = client
        .post(format!("https://{host}"))
        .header("Authorization", authorization)
        .header("Content-Type", "application/json; charset=utf-8")
        .header("Host", host)
        .header("X-TC-Action", "TextTranslateBatch")
        .header("X-TC-Version", "2018-03-21")
        .header("X-TC-Region", "ap-shanghai")
        .header("X-TC-Timestamp", timestamp.to_string())
        .body(payload)
        .send()
        .await
        .map_err(|e| format!("腾讯翻译君请求失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("腾讯翻译君解析失败: {e}"))?;

    if let Some(err) = resp["Response"]["Error"].as_object() {
        return Err(format!(
            "腾讯翻译君错误: {}",
            err.get("Message").and_then(|v| v.as_str()).unwrap_or("unknown")
        ));
    }

    let arr = resp["Response"]["TargetTextList"]
        .as_array()
        .ok_or_else(|| "腾讯翻译君缺少 TargetTextList".to_string())?;
    let out = arr
        .iter()
        .map(|v| v.as_str().unwrap_or("").to_string())
        .collect();
    Ok((out, "腾讯翻译君".to_string()))
}

async fn translate_youdao(
    client: &reqwest::Client,
    texts: &[String],
    target_lang: &str,
) -> Result<(Vec<String>, String), String> {
    let app_key = dpapi::get_secret("youdao_app_key")
        .ok_or_else(|| "未配置有道智云 AppKey".to_string())?;
    let app_secret = dpapi::get_secret("youdao_app_secret")
        .ok_or_else(|| "未配置有道智云 AppSecret".to_string())?;

    let to = match target_lang {
        "zh-CN" | "zh" => "zh-CHS",
        "en" | "en-US" => "en",
        "ja" => "ja",
        "ko" => "ko",
        other => other,
    };

    let joined = texts.join("\n");
    let salt = uuid::Uuid::new_v4().to_string();
    let curtime = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .to_string();

    let chars: Vec<char> = joined.chars().collect();
    let input_trunc = if chars.len() <= 20 {
        joined.clone()
    } else {
        let head: String = chars[..10].iter().collect();
        let tail: String = chars[chars.len() - 10..].iter().collect();
        format!("{head}{}{tail}", chars.len())
    };
    let sign = hex::encode(Sha256::digest(
        format!("{app_key}{input_trunc}{salt}{curtime}{app_secret}").as_bytes(),
    ));

    let resp: Value = client
        .post("https://openapi.youdao.com/api")
        .form(&[
            ("q", joined.as_str()),
            ("from", "auto"),
            ("to", to),
            ("appKey", app_key.as_str()),
            ("salt", salt.as_str()),
            ("sign", sign.as_str()),
            ("signType", "v3"),
            ("curtime", curtime.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("有道智云请求失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("有道智云解析失败: {e}"))?;

    if resp["errorCode"].as_str() != Some("0") {
        return Err(format!(
            "有道智云错误码: {}",
            resp["errorCode"].as_str().unwrap_or("unknown")
        ));
    }

    let translated = resp["translation"][0].as_str().unwrap_or("");
    let mut out: Vec<String> = translated.lines().map(|s| s.to_string()).collect();
    out.resize(texts.len(), String::new());
    Ok((out, "有道智云".to_string()))
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(msg);
    mac.finalize().into_bytes().to_vec()
}

/// Converts UNIX epoch seconds to UTC YYYY-MM-DD without pulling chrono.
fn utc_date_ymd(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}
