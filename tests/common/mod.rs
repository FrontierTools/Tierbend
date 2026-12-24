#![allow(dead_code, unused_imports)]
pub use std::sync::atomic::{AtomicUsize, Ordering};
pub use std::sync::{Arc, RwLock};

pub use axum::body::Body;
pub use axum::extract::State;
pub use axum::http::{header, HeaderMap, StatusCode};
pub use axum::response::{IntoResponse, Response};
pub use axum::routing::{get, post};
pub use axum::{Json, Router};
pub use serde_json::{json, Value};
pub use futures_util::{SinkExt, StreamExt};
pub use tempfile::TempDir;
pub use tokio_tungstenite::connect_async;
pub use tokio_tungstenite::tungstenite::client::IntoClientRequest;
pub use tokio_tungstenite::tungstenite::Message as WsMessage;
pub use tierbend::agents::AgentRuntime;
pub use tierbend::config;
pub use tierbend::server::{self, AppState, SharedState};
pub use tierbend::store::{RequestLog, Store};

pub struct Running {
    pub addr: String,
    pub cfg_path: std::path::PathBuf,
    pub _tmp: TempDir,
    pub handle: tokio::task::JoinHandle<()>,
}

pub static CAPTURED_CHAT: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());
/// 假 Claude 官方上游（`POST /official/v1/messages`）捕获的请求头（键小写）。
pub static CAPTURED_OFFICIAL_HEADERS: std::sync::Mutex<Vec<std::collections::HashMap<String, String>>> =
    std::sync::Mutex::new(Vec::new());

impl Drop for Running {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

pub async fn start_fake() -> u16 {
    let app = Router::new()
        .route("/go/v1", get(|| async { "ok" }))
        .route("/go/v1/models", get(fake_provider_models))
        .route("/go/v1/responses", post(fake_responses))
        .route("/go/v1/chat/completions", post(fake_chat))
        .route(
            "/go/v1/usage",
            get(|| async {
                Json(json!({
                    "usage": {
                        "rolling": {"status": "ok", "percent": 25, "resetsAt": "2099-01-01T00:00:00Z"},
                        "weekly": {"status": "ok", "percent": 40, "resetsAt": "2099-01-08T00:00:00Z"},
                        "monthly": {"status": "ok", "percent": 30, "resetsAt": "2099-02-01T00:00:00Z"}
                    }
                }))
            }),
        )
        .route("/go2/v1", get(|| async { "ok" }))
        .route("/go2/v1/responses", post(fake_responses))
        .route("/go3/v1", get(|| async { "ok" }))
        .route("/go3/v1/responses", post(fake_responses))
        .route(
            "/go3/v1/usage",
            get(|| async {
                Json(json!({
                    "usage": {
                        "rolling": {"status": "ok", "percent": 80, "resetsAt": "2099-01-01T00:00:00Z"},
                        "weekly": {"status": "ok", "percent": 30, "resetsAt": "2099-01-08T00:00:00Z"},
                        "monthly": {"status": "ok", "percent": 10, "resetsAt": "2099-02-01T00:00:00Z"}
                    }
                }))
            }),
        )
        .route(
            "/balance",
            get(|| async {
                Json(json!({
                    "is_available": true,
                    "balance_infos": [{"currency": "CNY", "total_balance": "12.34", "granted_balance": "0.00", "topped_up_balance": "12.34"}]
                }))
            }),
        )
        .route(
            "/go2/v1/usage",
            get(|| async {
                Json(json!({
                    "usage": {
                        "rolling": {"status": "rate-limited", "percent": 100, "resetsAt": "2099-01-01T00:00:00Z"},
                        "weekly": {"status": "ok", "percent": 80, "resetsAt": "2099-01-08T00:00:00Z"}
                    }
                }))
            }),
        )
        .route("/ds/v1", get(|| async { "ok" }))
        .route("/ds/v1/chat/completions", post(fake_chat))
        .route("/cap/v1", get(|| async { "ok" }))
        .route("/cap/v1/chat/completions", post(fake_chat_capture))
        .route("/quota/v1", get(|| async { "ok" }))
        .route("/quota/v1/responses", post(fake_responses))
        .route("/rate/v1", get(|| async { "ok" }))
        .route("/rate/v1/responses", post(fake_responses))
        .route("/official/responses", post(fake_official_responses))
        .route("/official/models", get(fake_official_models))
        .route("/official/v1/messages", post(fake_official_messages))
        .route("/tier/v1/responses", post(fake_responses))
        .route("/tier/usage", get(fake_tier_usage))
        .route("/rl/v1/responses", post(fake_rate_limit_error))
        .route("/bill/v1/responses", post(fake_billing_error))
        .route("/compact/v1/responses", post(fake_compaction_gateway))
        .route("/compactws/v1/responses", post(fake_compaction_gateway_ws))
        .route("/strict/v1/responses", post(fake_strict_responses))
        .route("/trunc/v1/responses", post(fake_truncated_responses))
        .route(
            "/truncchat/v1/chat/completions",
            post(fake_truncated_chat),
        )
        .route("/claude-usage", get(fake_claude_usage))
        .route("/codex-usage", get(fake_codex_usage))
        .route("/codex-reset-credits", get(fake_codex_reset_credits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

pub async fn fake_provider_models(headers: HeaderMap) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if auth != "Bearer good-key-1" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": {"message": format!("invalid api key: {auth}")}})),
        )
            .into_response();
    }
    Json(json!({
        "data": [
            {"id": "model-b", "owned_by": "fake"},
            {"id": "embed-1", "supported_endpoint_types": ["embeddings"]},
            {"id": "image-1", "supported_endpoint_types": ["image-generation", "openai"]},
            {"id": "model-a", "owned_by": "fake"}
        ]
    }))
    .into_response()
}

pub fn is_bad(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("bad-key"))
        .unwrap_or(false)
}

pub fn responses_usage_for(model: &str) -> Value {
    if model == "quota-ok" {
        json!({
            "input_tokens": 1000,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens": 0,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": 1000
        })
    } else {
        json!({
            "input_tokens": 1000,
            "input_tokens_details": {"cached_tokens": 200},
            "output_tokens": 500,
            "output_tokens_details": {"reasoning_tokens": 100},
            "total_tokens": 1500
        })
    }
}

pub fn chat_usage_for(model: &str) -> Value {
    if model == "quota-ok" {
        json!({
            "prompt_tokens": 1000,
            "completion_tokens": 0,
            "total_tokens": 1000,
            "prompt_tokens_details": {"cached_tokens": 0},
            "completion_tokens_details": {"reasoning_tokens": 0}
        })
    } else {
        json!({
            "prompt_tokens": 1000,
            "completion_tokens": 500,
            "total_tokens": 1500,
            "prompt_tokens_details": {"cached_tokens": 200},
            "completion_tokens_details": {"reasoning_tokens": 100}
        })
    }
}

pub fn rfc3339_from(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub async fn fake_tier_usage(headers: HeaderMap) -> Json<Value> {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let key = auth.strip_prefix("Bearer ").unwrap_or(auth).trim();
    let now = chrono::Utc::now().timestamp();
    let win = |percent: f64, reset_secs: i64, status: &str| {
        json!({"percent": percent, "status": status, "resetsAt": rfc3339_from(now + reset_secs)})
    };
    let usage = match key {
        // Go-A: 月剩余 50% / 5 天 = 10%/天；Go-B: 月剩余 70% / 10 天 = 7%/天
        // 旧 quota 策略会选剩余比例更高的 B，tiered 应选按天折算更高的 A
        "good-key-a" => json!({
            "rolling": win(20.0, 3 * 3600, "ok"),
            "weekly": win(20.0, 5 * 86400, "ok"),
            "monthly": win(50.0, 5 * 86400, "ok")
        }),
        "good-key-b" => json!({
            "rolling": win(20.0, 3 * 3600, "ok"),
            "weekly": win(20.0, 5 * 86400, "ok"),
            "monthly": win(30.0, 10 * 86400, "ok")
        }),
        // Go-M: 月窗口 100% 限流（整体 hard）；Go-W: 只有周/5h 窗口
        "good-key-m" => json!({
            "rolling": win(20.0, 3 * 3600, "ok"),
            "weekly": win(20.0, 5 * 86400, "ok"),
            "monthly": win(100.0, 5 * 86400, "rate-limited")
        }),
        // 新账号（如刚购入第 2 天）：已用 35%、时间进度约 6% → 超出进度 +29%，分数 .72
        "good-key-new" => json!({
            "rolling": win(20.0, 3 * 3600, "ok"),
            "weekly": win(50.0, 5 * 86400, "ok"),
            "monthly": win(35.0, 29 * 86400, "ok")
        }),
        // 老账号但进度更接近：已用 93%、时间进度约 81% → 超出进度 +12%，分数 .88
        "good-key-ahead" => json!({
            "rolling": win(20.0, 3 * 3600, "ok"),
            "weekly": win(15.0, 5 * 86400, "ok"),
            "monthly": win(93.0, 6 * 86400, "ok")
        }),
        "good-key-w" => json!({
            "rolling": win(20.0, 3 * 3600, "ok"),
            "weekly": win(20.0, 5 * 86400, "ok")
        }),
        _other => json!({
            "rolling": win(20.0, 3 * 3600, "ok"),
            "weekly": win(20.0, 5 * 86400, "ok"),
            "monthly": win(30.0, 10 * 86400, "ok")
        }),
    };
    let _ = key;
    Json(json!({ "usage": usage }))
}

pub async fn fake_rate_limit_error() -> Response {
    let mut resp = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({
            "error": {
                "message": "Rate limit reached for requests per minute (RPM)",
                "type": "rate_limit_error",
                "code": "rate_limit_exceeded"
            }
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert("retry-after", header::HeaderValue::from_static("2"));
    resp
}

pub async fn fake_billing_error() -> Response {
    (
        StatusCode::from_u16(402).unwrap(),
        Json(json!({"error": {"message": "Insufficient Balance", "type": "invalid_request_error"}})),
    )
        .into_response()
}

pub async fn fake_official_responses(headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let account = headers
        .get("chatgpt-account-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let parsed = serde_json::from_slice::<Value>(&body).ok();
    let model = parsed
        .as_ref()
        .and_then(|v| v.get("model").and_then(|m| m.as_str()))
        .unwrap_or("")
        .to_string();
    let stream = parsed
        .as_ref()
        .and_then(|v| v.get("stream").and_then(|m| m.as_bool()))
        .unwrap_or(false);
    if auth != "Bearer official-access-token" || account != "acct-123" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "bad official headers", "auth": auth, "account": account})),
        )
            .into_response();
    }
    // 模拟官方 ChatGPT 后端：请求里出现 Tierbend 池内压缩产生的密文条目时无法解密校验。
    if let Some(bad) = parsed
        .as_ref()
        .and_then(|v| v.get("input"))
        .and_then(Value::as_array)
        .and_then(|items| {
            items.iter().find(|item| {
                matches!(
                    item.get("type").and_then(Value::as_str),
                    Some("compaction" | "compaction_summary" | "context_compaction")
                ) && item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .is_some_and(|enc| enc.starts_with("tierbend-compaction:v1"))
            })
        })
    {
        let id = bad.get("id").and_then(Value::as_str).unwrap_or("cmp_foreign");
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": {
                    "type": "invalid_request_error",
                    "message": format!(
                        "The encrypted content for item {id} could not be verified. Reason: Encrypted content could not be decrypted or parsed."
                    )
                }
            })),
        )
            .into_response();
    }
    if stream {
        let sequential = parsed
            .as_ref()
            .and_then(|v| v.pointer("/stream_options/reasoning_summary_delivery"))
            .and_then(|v| v.as_str())
            == Some("sequential_cutoff");
        let sse = if sequential {
            // 真实官方 ChatGPT Codex 后端在 sequential_cutoff 下完全不发 reasoning_summary
            // 事件（delta / done 都没有）；Tierbend 应在转发前剥离该选项，这里保留分支用于
            // 发现回归：若选项没被剥离，测试将收不到 done 事件。
            format!(
                "event: response.created
data: {{\"type\":\"response.created\",\"official\":true,\"model\":\"{model}\"}}

data: [DONE]

"
            )
        } else {
            format!(
                "event: response.created
data: {{\"type\":\"response.created\",\"official\":true,\"model\":\"{model}\"}}

event: response.reasoning_summary_text.delta
data: {{\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_off\",\"summary_index\":0,\"delta\":\"offi\"}}

event: response.reasoning_summary_text.delta
data: {{\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_off\",\"summary_index\":0,\"delta\":\"cial\"}}

event: response.reasoning_summary_text.done
data: {{\"type\":\"response.reasoning_summary_text.done\",\"item_id\":\"rs_off\",\"summary_index\":0,\"text\":\"official\"}}

data: [DONE]

"
            )
        };
        // 真实官方 ChatGPT Codex 后端返回 SSE 时不带 Content-Type；这里同样省略，
        // 验证 Tierbend 仍按 SSE 转发并补齐 Content-Type（HTTP 与 WS 共用）。
        return Response::builder()
            .status(200)
            .body(Body::from(sse))
            .unwrap();
    }
    Json(json!({"official": true, "model": model, "auth": auth, "account": account})).into_response()
}

pub async fn fake_official_models() -> Json<Value> {
    Json(json!({
        "models": [
            {"slug": "gpt-6.3-astra", "display_name": "GPT-6.3-Astra", "visibility": "list"}
        ]
    }))
}

/// 假 Anthropic 官方上游：记录请求头；按 `stream` 返回非流 JSON 或标准 SSE（含 usage）。
pub async fn fake_official_messages(headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let mut captured = std::collections::HashMap::new();
    for (name, value) in headers.iter() {
        if let Ok(v) = value.to_str() {
            captured.insert(name.as_str().to_ascii_lowercase(), v.to_string());
        }
    }
    CAPTURED_OFFICIAL_HEADERS.lock().unwrap().push(captured);
    let parsed = serde_json::from_slice::<Value>(&body).ok();
    let model = parsed
        .as_ref()
        .and_then(|v| v.get("model").and_then(|m| m.as_str()))
        .unwrap_or("claude-sonnet-5-5")
        .to_string();
    let stream = parsed
        .as_ref()
        .and_then(|v| v.get("stream").and_then(|m| m.as_bool()))
        .unwrap_or(false);
    if stream {
        let sse = format!(
            "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_off\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"{model}\",\"content\":[],\"usage\":{{\"input_tokens\":10,\"cache_read_input_tokens\":2,\"cache_creation_input_tokens\":0,\"output_tokens\":0}}}}}}\n\nevent: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\nevent: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"official-ok\"}}}}\n\nevent: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\nevent: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":5}}}}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
        );
        return Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from(sse))
            .unwrap();
    }
    Json(json!({
        "id": "msg_off",
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [{"type": "text", "text": "official-ok"}],
        "usage": {
            "input_tokens": 10,
            "cache_read_input_tokens": 2,
            "cache_creation_input_tokens": 0,
            "output_tokens": 5
        }
    }))
    .into_response()
}

pub async fn fake_claude_usage(headers: HeaderMap) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let beta = headers
        .get("anthropic-beta")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != "Bearer claude-token" || beta != "oauth-2025-04-20" {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "bad claude auth"}})))
            .into_response();
    }
    Json(json!({
        "five_hour": {"utilization": 12.5, "resets_at": "2099-01-01T00:00:00Z"},
        "seven_day": {"utilization": 40.0, "resets_at": "2099-01-08T00:00:00Z"},
        "limits": [
            {"kind": "weekly_scoped", "group": "weekly", "percent": 22.0,
             "resets_at": "2099-01-08T00:00:00Z", "scope": {"model": {"display_name": "Opus"}}}
        ],
        "extra_usage": {"is_enabled": true, "monthly_limit": 50.0, "used_credits": 3.5,
                        "utilization": 7.0, "currency": "USD"}
    }))
    .into_response()
}

pub async fn fake_codex_usage(headers: HeaderMap) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let account = headers
        .get("chatgpt-account-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != "Bearer official-access-token" || account != "acct-123" {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "bad codex auth"}})))
            .into_response();
    }
    Json(json!({
        "plan_type": "plus",
        "rate_limit": {
            "primary_window": {"used_percent": 17.0, "limit_window_seconds": 18000, "reset_at": 4102444800_i64},
            "secondary_window": {"used_percent": 55.0, "limit_window_seconds": 604800, "reset_at": 4102444800_i64}
        },
        "credits": {"has_credits": true, "unlimited": false, "balance": "62500"}
    }))
    .into_response()
}

pub async fn fake_codex_reset_credits(headers: HeaderMap) -> Response {
    let beta = headers
        .get("openai-beta")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if beta != "codex-1" {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "missing beta"}))).into_response();
    }
    Json(json!({
        "credits": [
            {"status": "available", "expires_at": "2099-01-01T00:00:00Z"},
            {"status": "used", "expires_at": "2099-01-02T00:00:00Z"}
        ]
    }))
    .into_response()
}

/// 严格第三方原生 Responses 网关：Codex 只对 ChatGPT 后端发的私有字段到这里就 400，
/// 与 OpenCode Go 的 portable routing 报错一致（CC Switch #9042）。
pub fn reject_codex_openai_only_fields(body: &Value) -> Option<Response> {
    if body.get("access_programs").is_some() {
        return Some(
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "type": "error",
                    "error": {
                        "type": "invalid_request_error",
                        "message": "access_programs: requires a native Responses target; portable routing requires the full conversation in input"
                    }
                })),
            )
                .into_response(),
        );
    }
    let include_has_private = body
        .get("include")
        .and_then(|v| v.as_array())
        .is_some_and(|items| {
            items
                .iter()
                .any(|m| m.as_str() == Some("output.encrypted_content"))
        });
    let input_has_private = body
        .get("input")
        .and_then(|v| v.as_array())
        .is_some_and(|items| {
            items.iter().any(|item| {
                let Some(obj) = item.as_object() else {
                    return false;
                };
                obj.get("type").and_then(|v| v.as_str()) == Some("configuration_update")
                    || obj.contains_key("internal_chat_message_metadata_passthrough")
                    || obj.contains_key("encrypted_function_args")
                    || (obj.contains_key("encrypted_content")
                        && matches!(
                            obj.get("type").and_then(|v| v.as_str()),
                            Some("message")
                                | Some("local_shell_call")
                                | Some("function_call")
                                | Some("tool_search_call")
                                | Some("custom_tool_call")
                                | Some("web_search_call")
                                | Some("image_generation_call")
                        ))
            })
        });
    if include_has_private || input_has_private {
        return Some(
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "type": "error",
                    "error": {
                        "type": "invalid_request_error",
                        "message": "OpenAI-only Codex request fields are not accepted by third-party Responses upstream"
                    }
                })),
            )
                .into_response(),
        );
    }
    None
}

pub async fn fake_strict_responses(Json(body): Json<Value>) -> Response {
    CAPTURED_STRICT.lock().unwrap().push(body.clone());
    if let Some(resp) = reject_codex_openai_only_fields(&body) {
        return resp;
    }
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("m");
    Json(json!({
        "id": "resp_strict",
        "object": "response",
        "status": "completed",
        "model": model,
        "output": [{"type":"message","role":"assistant","content":[{"type":"output_text","text":"strict-ok"}]}],
        "usage": responses_usage_for(model)
    }))
    .into_response()
}

pub async fn fake_truncated_responses() -> Response {
    let sse = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_trunc\",\"status\":\"in_progress\"}}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"PARTIAL\"}\n\n"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .unwrap()
}

pub async fn fake_truncated_chat() -> Response {
    let sse = concat!(
        "data: {\"id\":\"chatcmpl-trunc\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"PARTIAL\"}}]}\n\n"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .unwrap()
}

pub async fn fake_responses(
    State(()): State<()>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if let Some(resp) = reject_codex_openai_only_fields(&body) {
        return resp;
    }
    if body.get("stream_options").is_some() || body.get("previous_response_id").is_some() {
        return (
            StatusCode::from_u16(405).unwrap(),
            Json(json!({
                "type": "error",
                "error": {
                    "type": "invalid_request_error",
                    "message": "stream_options: requires a native Responses target; portable routing requires the full conversation in input"
                }
            })),
        )
            .into_response();
    }
    if auth.contains("expired-key") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": {"message": "invalid api key"}})),
        )
            .into_response();
    }
    if is_bad(&headers) {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": {"message": "GoUsageLimitError resets in 2h 0m", "type": "rate_limit_error"}})),
        )
            .into_response();
        resp.headers_mut()
            .insert("retry-after", header::HeaderValue::from_static("7200"));
        return resp;
    }
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("m");
    let stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    let usage = responses_usage_for(model);
    let text = if model == "quota-ok" { "quota" } else { "hello" };
    if stream {
        let created = format!(
            "event: response.created\ndata: {}\n\n",
            json!({"type":"response.created","response":{"id":"resp_up","status":"in_progress"}})
        );
        let delta = format!(
            "event: response.output_text.delta\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","delta":text})
        );
        let completed = format!(
            "event: response.completed\ndata: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_up",
                    "status": "completed",
                    "output": [{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}],
                    "usage": usage
                }
            })
        );
        let reasoning = if model == "m-reasoning" {
            format!(
                "event: response.reasoning_summary_text.delta
data: {}

event: response.reasoning_summary_text.delta
data: {}

event: response.reasoning_summary_text.done
data: {}

",
                json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_up","summary_index":0,"delta":"Thi"}),
                json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_up","summary_index":0,"delta":"nk"}),
                json!({"type":"response.reasoning_summary_text.done","item_id":"rs_up","summary_index":0,"text":"Think"}),
            )
        } else {
            String::new()
        };
        let sse = format!("{created}{reasoning}{delta}{completed}");
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(sse))
            .unwrap();
    }
    Json(json!({
        "id": "resp_up",
        "object": "response",
        "status": "completed",
        "model": model,
        "output": [{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}],
        "usage": usage
    }))
    .into_response()
}

pub static CAPTURED_COMPACT: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());
pub static CAPTURED_COMPACT_WS: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());
pub static CAPTURED_STRICT: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());

/// 模拟 opencode-go 这类只把 Responses 翻译到 openai-chat 的第三方网关：遇到
/// `compaction_trigger` / `compaction` 项会直接 400。
pub async fn fake_compaction_gateway(Json(body): Json<Value>) -> Response {
    fake_compaction_gateway_inner(body, &CAPTURED_COMPACT).await
}

pub async fn fake_compaction_gateway_ws(Json(body): Json<Value>) -> Response {
    fake_compaction_gateway_inner(body, &CAPTURED_COMPACT_WS).await
}

pub async fn fake_compaction_gateway_inner(
    body: Value,
    captured: &std::sync::Mutex<Vec<Value>>,
) -> Response {
    captured.lock().unwrap().push(body.clone());
    if let Some(items) = body.get("input").and_then(|v| v.as_array()) {
        if let Some((idx, item)) = items.iter().enumerate().find(|(_, it)| {
            matches!(
                it.get("type").and_then(|v| v.as_str()),
                Some("compaction_trigger") | Some("compaction") | Some("context_compaction")
            )
        }) {
            let ty = item
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("compaction_trigger");
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "type": "error",
                    "error": {
                        "type": "invalid_request_error",
                        "message": format!("input[{idx}]: {ty} requires a native Responses compaction-capable upstream and cannot be translated to openai-chat")
                    }
                })),
            )
                .into_response();
        }
    }
    let stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("m");
    let blob = body.to_string();
    let text = if blob.contains("CONTEXT CHECKPOINT COMPACTION") {
        "SUMMARY: keep working on compaction fix"
    } else {
        "after-compact-reply"
    };
    let usage = json!({
        "input_tokens": 1200,
        "input_tokens_details": {"cached_tokens": 500},
        "output_tokens": 40,
        "output_tokens_details": {"reasoning_tokens": 0},
        "total_tokens": 1240
    });
    if stream {
        let item = json!({
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": text}]
        });
        let sse = format!(
            "event: response.created\ndata: {}\n\n\
             event: response.output_text.delta\ndata: {}\n\n\
             event: response.output_item.done\ndata: {}\n\n\
             event: response.completed\ndata: {}\n\n",
            json!({"type":"response.created","response":{"id":"resp_compact_up","status":"in_progress"}}),
            json!({"type":"response.output_text.delta","delta":text}),
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_compact_up",
                    "status": "completed",
                    "model": model,
                    "output": [item],
                    "usage": usage
                }
            }),
        );
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(sse))
            .unwrap();
    }
    Json(json!({
        "id": "resp_compact_up",
        "object": "response",
        "status": "completed",
        "model": model,
        "output": [{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}],
        "usage": usage
    }))
    .into_response()
}

pub async fn fake_chat_capture(
    State(()): State<()>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    CAPTURED_CHAT.lock().unwrap().push(body.clone());
    fake_chat(State(()), headers, Json(body)).await
}

pub async fn fake_chat(
    State(()): State<()>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if is_bad(&headers) {
        let mut resp = (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": {"message": "GoUsageLimitError resets in 2h 0m"}})),
        )
            .into_response();
        resp.headers_mut()
            .insert("retry-after", header::HeaderValue::from_static("7200"));
        return resp;
    }
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("m");
    let stream = body.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    let usage = chat_usage_for(model);
    let text = if model == "quota-ok" { "quota" } else { "hello-chat" };
    if stream {
        let sse = format!(
            concat!(
                "data: {{\"id\":\"chatcmpl-1\",\"created\":1,\"model\":\"x\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"hel\"}}}}]}}\n\n",
                "data: {{\"id\":\"chatcmpl-1\",\"created\":1,\"model\":\"x\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"lo-chat\"}},\"finish_reason\":\"stop\"}}]}}\n\n",
                "data: {}\n\n",
                "data: [DONE]\n\n"
            ),
            json!({"id":"chatcmpl-1","choices":[],"usage": usage})
        );
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(sse))
            .unwrap();
    }
    Json(json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "created": 1,
        "model": model,
        "choices": [{"index":0,"message":{"role":"assistant","content":text},"finish_reason":"stop"}],
        "usage": usage
    }))
    .into_response()
}

pub fn base_cfg(providers: &str, routes: &str, pricing: &str, default_model: &str) -> String {
    format!(
        r#"
server:
  host: 127.0.0.1
  port: 0
  client_keys: [test-key]
  dashboard_token: test-admin
  db_path: test.db
  max_inflight: 64
  max_body_mb: 8
  max_inflight_mb: 64
  default_model: {default_model}
pool:
  strategy: progress
  max_attempts: 3
  queue_timeout_seconds: 2
  sticky_wait_seconds: 0.2
  cooldown_seconds: 2
  quota:
    hard_floor: 0.02
    free_first: true
    below_floor: reject
    sync: pace
network:
  proxy:
    mode: off
providers:
{providers}
routes:
{routes}
{pricing}
"#
    )
}

pub async fn spawn_proxy(cfg_yaml: &str) -> Running {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let state: SharedState = Arc::new(RwLock::new(AppState::new(Arc::new(cfg)).unwrap()));
    let app = server::router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Running {
        addr,
        cfg_path,
        _tmp: tmp,
        handle,
    }
}

pub async fn spawn_proxy_with_agents(cfg_yaml: &str, agents: AgentRuntime) -> Running {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let mut app_state = AppState::new(Arc::new(cfg)).unwrap();
    app_state.agents = Arc::new(agents);
    let state: SharedState = Arc::new(RwLock::new(app_state));
    let app = server::router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Running {
        addr,
        cfg_path,
        _tmp: tmp,
        handle,
    }
}

pub fn official_base_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 共用 `CAPTURED_CHAT` 的测试必须串行，避免并发用例互相清空/读取别人的上游请求。
pub fn captured_chat_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub struct OfficialBaseEnvGuard {
    pub prev: Option<String>,
}

impl OfficialBaseEnvGuard {
    pub fn set(value: &str) -> Self {
        let prev = std::env::var("TIERBEND_CODEX_OFFICIAL_BASE").ok();
        std::env::set_var("TIERBEND_CODEX_OFFICIAL_BASE", value);
        Self { prev }
    }
}

impl Drop for OfficialBaseEnvGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            std::env::set_var("TIERBEND_CODEX_OFFICIAL_BASE", prev);
        } else {
            std::env::remove_var("TIERBEND_CODEX_OFFICIAL_BASE");
        }
    }
}

/// 管理 `TIERBEND_CLAUDE_OFFICIAL_BASE` 的测试守卫（Claude 官方透明直通假上游）。
pub struct ClaudeOfficialBaseEnvGuard {
    pub prev: Option<String>,
}

impl ClaudeOfficialBaseEnvGuard {
    pub fn set(value: &str) -> Self {
        let prev = std::env::var("TIERBEND_CLAUDE_OFFICIAL_BASE").ok();
        std::env::set_var("TIERBEND_CLAUDE_OFFICIAL_BASE", value);
        Self { prev }
    }
}

impl Drop for ClaudeOfficialBaseEnvGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            std::env::set_var("TIERBEND_CLAUDE_OFFICIAL_BASE", prev);
        } else {
            std::env::remove_var("TIERBEND_CLAUDE_OFFICIAL_BASE");
        }
    }
}

pub struct EnvVarsGuard {
    pub saved: Vec<(&'static str, Option<String>)>,
}

impl EnvVarsGuard {
    pub fn set(vars: &[(&'static str, String)]) -> Self {
        let saved = vars
            .iter()
            .map(|(key, value)| {
                let prev = std::env::var(key).ok();
                std::env::set_var(key, value);
                (*key, prev)
            })
            .collect();
        Self { saved }
    }
}

impl Drop for EnvVarsGuard {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..) {
            if let Some(prev) = prev {
                std::env::set_var(key, prev);
            } else {
                std::env::remove_var(key);
            }
        }
    }
}

pub fn seed_request(
    store: &Store,
    db_path: &std::path::Path,
    ts: i64,
    route: &str,
    provider: &str,
    app: &str,
    path: &str,
    subagent: bool,
    input_tokens: i64,
    output_tokens: i64,
) {
    let id = store
        .record_request(&RequestLog {
            route: route.to_string(),
            client_protocol: "responses".to_string(),
            aggregation: "all".to_string(),
            agent: String::new(),
            app: app.to_string(),
            provider: provider.to_string(),
            account: String::new(),
            upstream_model: route.to_string(),
            affinity_key: String::new(),
            status: 200,
            upstream_status: Some(200),
            stream: false,
            first_token_ms: None,
            duration_ms: 12,
            input_tokens,
            output_tokens,
            cache_read_tokens: 0,
            cache_create_tokens: 0,
            reasoning_tokens: 0,
            usage_estimated: false,
            weighted_units: 0.0,
            new_input_tokens: input_tokens,
            cost: 0.0,
            retries: 0,
            compact: false,
            subagent,
            path: path.to_string(),
            error: String::new(),
            attempts: Vec::new(),
            decision: String::new(),
        })
        .unwrap();
    let conn = rusqlite::Connection::open(db_path).unwrap();
    conn.execute(
        "UPDATE requests SET ts = ?1 WHERE id = ?2",
        rusqlite::params![ts, id],
    )
    .unwrap();
}

pub fn http() -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert("x-pool-token", header::HeaderValue::from_static("test-admin"));
    reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap()
}

pub fn http_no_admin() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

pub fn url(r: &Running, path: &str) -> String {
    format!("http://{}{}", r.addr, path)
}

pub async fn post_json(r: &Running, path: &str, body: Value) -> reqwest::Response {
    http()
        .post(url(r, path))
        .bearer_auth("test-key")
        .json(&body)
        .send()
        .await
        .unwrap()
}

pub fn providers_go_ds(port: u16) -> String {
    format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{port}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
  - name: ds
    wire: chat
    base_url: http://127.0.0.1:{port}/ds/v1
    auth: bearer
    accounts:
      - name: DS-1
        api_key: good-key-ds
        max_concurrency: 2
"#
    )
}

pub fn two_routes() -> &'static str {
    r#"  m-resp:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-chat:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
"#
}


// ---------------- 代理自动探测 ----------------

pub async fn start_http_proxy_stub() -> u16 {
    let app = Router::new()
        .route("/v1", get(|| async { "ok" }))
        .route("/v1/responses", post(fake_responses))
        .route("/v1/chat/completions", post(fake_chat));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

pub fn local_non_loopback_ip() -> Option<std::net::IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if ip.is_loopback() {
        None
    } else {
        Some(ip)
    }
}

pub type TestWs = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

pub async fn send_ws_json(ws: &mut TestWs, value: &Value) {
    let text = serde_json::to_string(value).unwrap();
    ws.send(WsMessage::Text(text.into())).await.unwrap();
}

pub async fn collect_ws_events(ws: &mut TestWs) -> Vec<Value> {
    let mut events = Vec::new();
    loop {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("timed out waiting for websocket event")
            .expect("websocket closed early")
            .expect("websocket read error");
        let WsMessage::Text(text) = msg else {
            continue;
        };
        let value: Value = serde_json::from_str(text.as_str()).unwrap();
        let kind = value["type"].as_str().unwrap_or("").to_string();
        events.push(value);
        if matches!(
            kind.as_str(),
            "response.completed" | "response.failed" | "response.incomplete" | "error"
        ) {
            break;
        }
    }
    events
}

