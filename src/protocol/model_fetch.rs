//! 供应商模型列表获取逻辑（从 CC Switch `services/model_fetch.rs` 移植的纯逻辑部分）。
//!
//! 通过 OpenAI 兼容的 `GET /v1/models`（或 `{base}/models`）端点列出模型；
//! 按候选 URL 顺序兜底，并兼容 OpenAI `data[]` 与 Codex 目录 `models[]` 两种响应形状。
//! 网络请求由 [`crate::server`] 的接口层负责，这里只做 URL 构造、请求头构造与响应解析。

use std::collections::BTreeMap;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 获取到的模型信息
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FetchedModel {
    pub id: String,
    pub owned_by: Option<String>,
}

/// 已知的「Anthropic 协议兼容子路径」后缀；按长度降序排列，最长前缀优先匹配。
const KNOWN_COMPAT_SUFFIXES: &[&str] = &[
    "/api/claudecode",
    "/api/anthropic",
    "/apps/anthropic",
    "/api/coding",
    "/claudecode",
    "/anthropic",
    "/step_plan",
    "/coding",
    "/claude",
];

/// new-api 的非对话接口类型：图片、视频、向量、重排。
const NON_CHAT_ENDPOINT_TYPES: &[&str] = &[
    "image-generation",
    "openai-video",
    "embeddings",
    "jina-rerank",
];

const MAX_REQUEST_HEADERS: usize = 64;
const MAX_HEADER_NAME_BYTES: usize = 256;
const MAX_HEADER_VALUE_BYTES: usize = 16 * 1024;
const ERROR_BODY_MAX_CHARS: usize = 512;

fn ends_with_version_segment(url: &str) -> bool {
    let last = url.rsplit('/').next().unwrap_or("");
    last.strip_prefix('v')
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn strip_compat_suffix(base_url: &str) -> Option<&str> {
    for suffix in KNOWN_COMPAT_SUFFIXES {
        if base_url.ends_with(*suffix) {
            return Some(&base_url[..base_url.len() - suffix.len()]);
        }
    }
    None
}

/// 构造模型列表端点的候选 URL（保序去重）。
pub fn build_models_url_candidates(
    base_url: &str,
    is_full_url: bool,
    models_url_override: Option<&str>,
) -> Result<Vec<String>, String> {
    if let Some(raw) = models_url_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(vec![trimmed.to_string()]);
        }
    }

    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Base URL 为空，无法获取模型列表".to_string());
    }

    let mut candidates: Vec<String> = Vec::new();

    if is_full_url {
        if let Some(idx) = trimmed.find("/v1/") {
            candidates.push(format!("{}/v1/models", &trimmed[..idx]));
        } else if let Some(idx) = trimmed.rfind('/') {
            let root = &trimmed[..idx];
            if root.contains("://") && root.len() > root.find("://").unwrap() + 3 {
                candidates.push(format!("{root}/v1/models"));
            }
        }
        if candidates.is_empty() {
            return Err("无法从完整请求地址推导模型列表端点".to_string());
        }
        return Ok(candidates);
    }

    if ends_with_version_segment(trimmed) {
        candidates.push(format!("{trimmed}/models"));
        if !trimmed.ends_with("/v1") {
            candidates.push(format!("{trimmed}/v1/models"));
        }
    } else {
        candidates.push(format!("{trimmed}/v1/models"));
    }

    if let Some(stripped) = strip_compat_suffix(trimmed) {
        let root = stripped.trim_end_matches('/');
        if !root.is_empty() && root.contains("://") {
            candidates.push(format!("{root}/v1/models"));
            candidates.push(format!("{root}/models"));
            if trimmed.ends_with("/apps/anthropic") {
                candidates.push(format!("{root}/compatible-mode/v1/models"));
            }
        }
    }

    let mut unique: Vec<String> = Vec::with_capacity(candidates.len());
    for url in candidates {
        if !unique.iter().any(|u| u == &url) {
            unique.push(url);
        }
    }
    Ok(unique)
}

fn is_non_chat_entry(entry: &Value) -> bool {
    let types = entry.get("supported_endpoint_types").and_then(Value::as_array);
    let Some(types) = types else {
        return false;
    };
    types
        .first()
        .and_then(Value::as_str)
        .is_some_and(|t| NON_CHAT_ENDPOINT_TYPES.contains(&t))
}

/// 解析模型列表响应；优先 `data[]`（OpenAI/Anthropic），否则 `models[]`（Codex 目录）。
pub fn parse_models_response(value: &Value, include_non_chat_models: bool) -> Vec<FetchedModel> {
    let mut by_id: BTreeMap<String, FetchedModel> = BTreeMap::new();

    if let Some(data) = value.get("data").and_then(Value::as_array) {
        for entry in data {
            if !include_non_chat_models && is_non_chat_entry(entry) {
                continue;
            }
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let id = id.trim();
            if id.is_empty() {
                continue;
            }
            by_id.entry(id.to_string()).or_insert_with(|| FetchedModel {
                id: id.to_string(),
                owned_by: entry
                    .get("owned_by")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            });
        }
    } else if let Some(models) = value.get("models").and_then(Value::as_array) {
        for entry in models {
            let id = ["slug", "id"]
                .iter()
                .find_map(|key| entry.get(*key).and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let name = entry.get("name").and_then(Value::as_str)?.trim();
                    name.strip_prefix("models/").filter(|s| !s.is_empty())
                });
            let Some(id) = id else {
                continue;
            };
            by_id.entry(id.to_string()).or_insert_with(|| FetchedModel {
                id: id.to_string(),
                owned_by: None,
            });
        }
    }

    by_id.into_values().collect()
}

/// 构造拉取模型列表的请求头。
///
/// `auth` 支持 `bearer` / `x-api-key` / `none`；自定义请求头最后写入，可覆盖默认头。
/// `session_id` / `account_name` 用于渲染供应商头里的 `{session}` / `{account}` 占位符。
pub fn build_model_fetch_headers(
    api_key: &str,
    auth: &str,
    request_headers: &BTreeMap<String, String>,
    session_id: &str,
    account_name: &str,
) -> Result<HeaderMap, String> {
    let api_key = api_key.trim();
    let auth_lower = auth.trim().to_ascii_lowercase();
    if request_headers.len() > MAX_REQUEST_HEADERS {
        return Err(format!(
            "请求头过多（最多 {MAX_REQUEST_HEADERS} 个）"
        ));
    }
    if api_key.is_empty() && request_headers.is_empty() && auth_lower != "none" {
        return Err("请先填写 API Key 或配置请求头".to_string());
    }

    let mut headers = HeaderMap::new();
    if !api_key.is_empty() {
        match auth_lower.as_str() {
            "none" => {}
            "x-api-key" => {
                let value = HeaderValue::from_str(api_key)
                    .map_err(|e| format!("API Key 不是合法的请求头值: {e}"))?;
                headers.insert(HeaderName::from_static("x-api-key"), value);
                headers.insert(
                    HeaderName::from_static("anthropic-version"),
                    HeaderValue::from_static("2023-06-01"),
                );
            }
            _ => {
                let value = HeaderValue::from_str(&format!("Bearer {api_key}"))
                    .map_err(|e| format!("API Key 不是合法的请求头值: {e}"))?;
                headers.insert(AUTHORIZATION, value);
            }
        }
    }

    for (raw_name, raw_value) in request_headers {
        let name = raw_name.trim();
        if name.is_empty() || name.len() > MAX_HEADER_NAME_BYTES {
            return Err(format!("请求头名称不合法：{raw_name}"));
        }
        if raw_value.len() > MAX_HEADER_VALUE_BYTES {
            return Err(format!("请求头 {name} 的值过长"));
        }
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| format!("请求头名称不合法 {name}: {e}"))?;
        let rendered = raw_value
            .replace("{session}", session_id)
            .replace("{account}", account_name);
        let value = HeaderValue::from_str(&rendered)
            .map_err(|e| format!("请求头 {name} 的值不合法: {e}"))?;
        headers.insert(name, value);
    }

    // 兜底 User-Agent：避免前置 WAF 对无 UA 请求返回 403。
    headers.entry(USER_AGENT).or_insert_with(|| {
        HeaderValue::from_str(&format!("tierbend/{}", env!("CARGO_PKG_VERSION")))
            .unwrap_or_else(|_| HeaderValue::from_static("tierbend"))
    });

    Ok(headers)
}

/// 截断错误响应体并移除已知密钥，避免把凭据回显到前端。
pub fn redact_model_fetch_error_body(body: &str, secrets: &[String]) -> String {
    let mut redacted = body.to_string();
    for secret in secrets {
        if secret.is_empty() {
            continue;
        }
        redacted = redacted.replace(secret, "***");
    }
    if redacted.chars().count() <= ERROR_BODY_MAX_CHARS {
        return redacted;
    }
    let mut out: String = redacted.chars().take(ERROR_BODY_MAX_CHARS).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn candidates_cover_versioned_and_compat_bases() {
        assert_eq!(
            build_models_url_candidates("https://opencode.ai/zen/go/v1", false, None).unwrap(),
            vec!["https://opencode.ai/zen/go/v1/models"]
        );
        assert_eq!(
            build_models_url_candidates("https://open.bigmodel.cn/api/coding/paas/v4", false, None)
                .unwrap(),
            vec![
                "https://open.bigmodel.cn/api/coding/paas/v4/models",
                "https://open.bigmodel.cn/api/coding/paas/v4/v1/models"
            ]
        );
        assert_eq!(
            build_models_url_candidates("https://api.deepseek.com/anthropic", false, None).unwrap(),
            vec![
                "https://api.deepseek.com/anthropic/v1/models",
                "https://api.deepseek.com/v1/models",
                "https://api.deepseek.com/models"
            ]
        );
        assert_eq!(
            build_models_url_candidates("https://dashscope.aliyuncs.com/apps/anthropic", false, None)
                .unwrap(),
            vec![
                "https://dashscope.aliyuncs.com/apps/anthropic/v1/models",
                "https://dashscope.aliyuncs.com/v1/models",
                "https://dashscope.aliyuncs.com/models",
                "https://dashscope.aliyuncs.com/compatible-mode/v1/models"
            ]
        );
        assert_eq!(
            build_models_url_candidates(
                "https://x.example/v1",
                false,
                Some("https://x.example/custom/models")
            )
            .unwrap(),
            vec!["https://x.example/custom/models"]
        );
        assert!(build_models_url_candidates("  ", false, None).is_err());
    }

    #[test]
    fn parses_openai_and_catalog_shapes_and_filters_non_chat() {
        let openai = json!({
            "data": [
                {"id": "gpt-5.1", "owned_by": "openai"},
                {"id": "embed-1", "supported_endpoint_types": ["embeddings"]},
                {"id": "img-1", "supported_endpoint_types": ["image-generation", "openai"]},
                {"id": "claude-sonnet-5", "supported_endpoint_types": ["openai"]},
                {"id": "gpt-5.1", "owned_by": "dup"},
                {"id": ""}
            ]
        });
        let models = parse_models_response(&openai, false);
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["claude-sonnet-5", "gpt-5.1"]
        );
        assert_eq!(models[1].owned_by.as_deref(), Some("openai"));

        let catalog = json!({
            "models": [
                {"slug": "gpt-5.1"},
                {"id": "deepseek-v4.1-flash"},
                {"name": "models/gemini-3-pro"},
                {"name": "only-display-name"},
                {}
            ]
        });
        let models = parse_models_response(&catalog, false);
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["deepseek-v4.1-flash", "gemini-3-pro", "gpt-5.1"]
        );
    }

    #[test]
    fn builds_auth_headers_and_renders_provider_headers() {
        let bearer =
            build_model_fetch_headers("sk-test", "bearer", &BTreeMap::new(), "sess", "Go-1").unwrap();
        assert_eq!(bearer["authorization"], "Bearer sk-test");
        assert!(bearer[USER_AGENT].to_str().unwrap().starts_with("tierbend/"));

        let mut headers = BTreeMap::new();
        headers.insert("x-opencode-session".to_string(), "{session}".to_string());
        headers.insert("X-Account".to_string(), "{account}".to_string());
        let anthropic =
            build_model_fetch_headers("ant-key", "x-api-key", &headers, "s1", "A1").unwrap();
        assert_eq!(anthropic["x-api-key"], "ant-key");
        assert_eq!(anthropic["anthropic-version"], "2023-06-01");
        assert_eq!(anthropic["x-opencode-session"], "s1");
        assert_eq!(anthropic["x-account"], "A1");
        assert!(!anthropic.contains_key(AUTHORIZATION));

        assert!(build_model_fetch_headers("", "bearer", &BTreeMap::new(), "s", "a").is_err());
        let none = build_model_fetch_headers("", "none", &BTreeMap::new(), "s", "a").unwrap();
        assert_eq!(none.len(), 1, "only default UA");
    }

    #[test]
    fn error_body_is_redacted_and_truncated() {
        let long = format!("bad sk-secret {}", "x".repeat(800));
        let out = redact_model_fetch_error_body(&long, &["sk-secret".to_string()]);
        assert!(out.contains("***"));
        assert!(!out.contains("sk-secret"));
        assert!(out.chars().count() <= ERROR_BODY_MAX_CHARS + 1);
    }
}
