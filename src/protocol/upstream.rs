//! 出站请求构造：URL、鉴权/必需头、流式读取工具。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::Response;
use serde_json::Value;

use crate::config::{AccountConfig, AuthKind, ProviderConfig, Wire};
use crate::network::{ResolvedPath, DEFAULT_UA};

pub const FORWARD_BY_DEFAULT: &[&str] = &["user-agent", "originator", "openai-beta", "accept-language"];

pub fn endpoint_url(provider: &ProviderConfig) -> String {
    let suffix = match provider.wire {
        Wire::Responses => "/responses",
        Wire::Chat => "/chat/completions",
    };
    format!("{}{}", provider.url(), suffix)
}

pub fn build_headers(
    provider: &ProviderConfig,
    account: &AccountConfig,
    inbound: &HashMap<String, String>,
    session_id: &str,
    stream: bool,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut insert = |name: &str, value: &str| {
        if let (Ok(n), Ok(v)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            headers.insert(n, v);
        }
    };
    insert("Content-Type", "application/json");
    insert(
        "Accept",
        if stream {
            "text/event-stream"
        } else {
            "application/json"
        },
    );
    insert("Accept-Encoding", "identity");
    let ua = inbound
        .get("user-agent")
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.as_str())
        .unwrap_or(DEFAULT_UA);
    insert("User-Agent", ua);

    let mut forward: HashSet<String> = FORWARD_BY_DEFAULT.iter().map(|s| s.to_string()).collect();
    for h in &provider.forward_headers {
        forward.insert(h.to_lowercase());
    }
    for name in forward {
        if name == "user-agent" {
            continue;
        }
        if let Some(v) = inbound.get(&name) {
            if !v.is_empty() {
                insert(&name, v);
            }
        }
    }

    match provider.auth {
        AuthKind::Bearer => {
            if !account.resolved_key.is_empty() {
                insert("Authorization", &format!("Bearer {}", account.resolved_key));
            }
        }
        AuthKind::XApiKey => {
            if !account.resolved_key.is_empty() {
                insert("x-api-key", &account.resolved_key);
            }
        }
        AuthKind::None => {}
    }

    for (k, v) in &provider.headers {
        let rendered = v
            .replace("{session}", session_id)
            .replace("{account}", &account.name);
        insert(k, &rendered);
    }
    headers
}

pub async fn post(
    path: &ResolvedPath,
    provider: &ProviderConfig,
    account: &AccountConfig,
    body: bytes::Bytes,
    inbound: &HashMap<String, String>,
    session_id: &str,
    stream: bool,
) -> Result<Response, String> {
    let url = endpoint_url(provider);
    let headers = build_headers(provider, account, inbound, session_id, stream);
    let fut = path
        .client
        .post(&url)
        .headers(headers)
        .body(body)
        .send();
    match tokio::time::timeout(Duration::from_secs(180), fut).await {
        Ok(Ok(resp)) => Ok(resp),
        Ok(Err(e)) => Err(format!("上游连接失败: {e}")),
        Err(_) => Err("上游连接超时".into()),
    }
}

pub async fn read_limited_text(resp: Response, limit: usize) -> String {
    let mut chunks: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(item) = stream.next().await {
        match item {
            Ok(bytes) => {
                let remain = limit.saturating_sub(chunks.len());
                if remain == 0 {
                    break;
                }
                chunks.extend_from_slice(&bytes[..bytes.len().min(remain)]);
                if chunks.len() >= limit {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&chunks).to_string()
}

pub async fn read_all_json(resp: Response, limit: usize) -> Result<Value, String> {
    let text = read_limited_text(resp, limit).await;
    serde_json::from_str(&text).map_err(|e| format!("上游响应不是合法 JSON: {e}"))
}

pub fn retry_after_seconds(headers: &HeaderMap) -> Option<f64> {
    let value = headers.get("retry-after")?.to_str().ok()?.trim().to_string();
    if let Ok(v) = value.parse::<f64>() {
        return Some(v.max(0.0));
    }
    // HTTP-date（RFC 2822/1123）
    let dt = chrono::DateTime::parse_from_rfc2822(&value).ok()?;
    Some((dt.timestamp() as f64 - chrono::Utc::now().timestamp() as f64).max(0.0))
}

pub fn estimate_request_tokens(payload: &Value) -> f64 {
    // 粗略估算：输入文本 char/4 + max_output_tokens 或默认 512
    let text_len = payload
        .get("input")
        .map(|v| v.to_string().chars().count())
        .unwrap_or(0)
        + payload
            .get("instructions")
            .and_then(|v| v.as_str())
            .map(|s| s.chars().count())
            .unwrap_or(0)
        + payload
            .get("messages")
            .map(|v| v.to_string().chars().count())
            .unwrap_or(0);
    let input_est = (text_len as f64 / 4.0).max(16.0);
    let max_out = payload
        .get("max_output_tokens")
        .or_else(|| payload.get("max_tokens"))
        .and_then(|v| v.as_f64())
        .filter(|v| *v > 0.0)
        .unwrap_or(512.0)
        .min(8192.0);
    input_est + max_out
}
