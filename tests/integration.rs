use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use futures_util::{SinkExt, StreamExt};
use tempfile::TempDir;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tierbend::agents::AgentRuntime;
use tierbend::config;
use tierbend::server::{self, AppState, SharedState};
use tierbend::store::{RequestLog, Store};

struct Running {
    addr: String,
    cfg_path: std::path::PathBuf,
    _tmp: TempDir,
    handle: tokio::task::JoinHandle<()>,
}

static CAPTURED_CHAT: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());

impl Drop for Running {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_fake() -> u16 {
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

async fn fake_provider_models(headers: HeaderMap) -> Response {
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

fn is_bad(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("bad-key"))
        .unwrap_or(false)
}

fn responses_usage_for(model: &str) -> Value {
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

fn chat_usage_for(model: &str) -> Value {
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

fn rfc3339_from(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

async fn fake_tier_usage(headers: HeaderMap) -> Json<Value> {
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

async fn fake_rate_limit_error() -> Response {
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

async fn fake_billing_error() -> Response {
    (
        StatusCode::from_u16(402).unwrap(),
        Json(json!({"error": {"message": "Insufficient Balance", "type": "invalid_request_error"}})),
    )
        .into_response()
}

async fn fake_official_responses(headers: HeaderMap, body: axum::body::Bytes) -> Response {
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

async fn fake_official_models() -> Json<Value> {
    Json(json!({
        "models": [
            {"slug": "gpt-6.3-astra", "display_name": "GPT-6.3-Astra", "visibility": "list"}
        ]
    }))
}

async fn fake_claude_usage(headers: HeaderMap) -> Response {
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

async fn fake_codex_usage(headers: HeaderMap) -> Response {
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

async fn fake_codex_reset_credits(headers: HeaderMap) -> Response {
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
fn reject_codex_openai_only_fields(body: &Value) -> Option<Response> {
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

async fn fake_strict_responses(Json(body): Json<Value>) -> Response {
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

async fn fake_truncated_responses() -> Response {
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

async fn fake_truncated_chat() -> Response {
    let sse = concat!(
        "data: {\"id\":\"chatcmpl-trunc\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"PARTIAL\"}}]}\n\n"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(sse))
        .unwrap()
}

async fn fake_responses(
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

static CAPTURED_COMPACT: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());
static CAPTURED_COMPACT_WS: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());
static CAPTURED_STRICT: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());

/// 模拟 opencode-go 这类只把 Responses 翻译到 openai-chat 的第三方网关：遇到
/// `compaction_trigger` / `compaction` 项会直接 400。
async fn fake_compaction_gateway(Json(body): Json<Value>) -> Response {
    fake_compaction_gateway_inner(body, &CAPTURED_COMPACT).await
}

async fn fake_compaction_gateway_ws(Json(body): Json<Value>) -> Response {
    fake_compaction_gateway_inner(body, &CAPTURED_COMPACT_WS).await
}

async fn fake_compaction_gateway_inner(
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

async fn fake_chat_capture(
    State(()): State<()>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    CAPTURED_CHAT.lock().unwrap().push(body.clone());
    fake_chat(State(()), headers, Json(body)).await
}

async fn fake_chat(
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

fn base_cfg(providers: &str, routes: &str, pricing: &str, default_model: &str) -> String {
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

async fn spawn_proxy(cfg_yaml: &str) -> Running {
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

async fn spawn_proxy_with_agents(cfg_yaml: &str, agents: AgentRuntime) -> Running {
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

fn official_base_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 共用 `CAPTURED_CHAT` 的测试必须串行，避免并发用例互相清空/读取别人的上游请求。
fn captured_chat_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct OfficialBaseEnvGuard {
    prev: Option<String>,
}

impl OfficialBaseEnvGuard {
    fn set(value: &str) -> Self {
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

struct EnvVarsGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvVarsGuard {
    fn set(vars: &[(&'static str, String)]) -> Self {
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

fn seed_request(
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

fn http() -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert("x-pool-token", header::HeaderValue::from_static("test-admin"));
    reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()
        .unwrap()
}

fn http_no_admin() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn url(r: &Running, path: &str) -> String {
    format!("http://{}{}", r.addr, path)
}

async fn post_json(r: &Running, path: &str, body: Value) -> reqwest::Response {
    http()
        .post(url(r, path))
        .bearer_auth("test-key")
        .json(&body)
        .send()
        .await
        .unwrap()
}

fn providers_go_ds(port: u16) -> String {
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

fn two_routes() -> &'static str {
    r#"  m-resp:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-chat:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
"#
}

#[tokio::test]
async fn models_and_responses_passthrough() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();

    let models: Value = client
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(ids.contains(&"m-resp") && ids.contains(&"m-chat"));

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("user-agent", "codex_cli_rs/0.55.0")
        .json(&json!({"model":"m-resp","input":"hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello");

    let reqs: Value = client
        .get(url(&proxy, "/api/requests?limit=5"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let first = &reqs["requests"][0];
    assert_eq!(first["route"], "m-resp");
    assert_eq!(first["account"], "Go-1");
    assert_eq!(first["input_tokens"], 1000);
    assert_eq!(first["new_input_tokens"], 800);
    assert_eq!(first["app"], "Codex");
    let cost = first["cost"].as_f64().unwrap();
    assert!((cost - 0.00232).abs() < 1e-9, "cost={cost}");
    assert!((first["weighted_units"].as_f64().unwrap() - 0.00232).abs() < 1e-9);

    // 成本/用量统计筛选（provider/model/app）
    let filtered: Value = client
        .get(url(&proxy, "/api/usage?range=today&provider=go&model=m-resp&app=Codex"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered["summary"]["requests"], 1);
    assert_eq!(filtered["summary"]["new_input_tokens"], 800);
    assert!((filtered["summary"]["cost"].as_f64().unwrap() - 0.00232).abs() < 1e-9);
    assert_eq!(filtered["currency"], "USD");
    assert!(filtered["filters"]["apps"].as_array().unwrap().iter().any(|v| v == "Codex"));
    let miss: Value = client
        .get(url(&proxy, "/api/usage?range=today&provider=ds"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(miss["summary"]["requests"], 0);

    // 请求日志筛选与速度/首字字段
    let logs: Value = client
        .get(url(&proxy, "/api/requests?range=today&provider=go&ok=true"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(logs["requests"].as_array().unwrap().len(), 1);
    let nofail: Value = client
        .get(url(&proxy, "/api/requests?range=today&ok=false"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nofail["requests"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn chat_translation_nonstream_and_stream() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-chat","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "DS-1");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello-chat");

    let resp = post_json(
        &proxy,
        "/v1/messages",
        json!({"model":"m-chat","max_tokens":64,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["content"][0]["text"], "hello-chat");
    assert_eq!(body["stop_reason"], "end_turn");

    let resp = post_json(
        &proxy,
        "/v1/messages",
        json!({"model":"m-resp","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("event: message_start"), "{text}");
    assert!(text.contains("event: content_block_delta"), "{text}");
    assert!(text.contains("hello"), "{text}");
    assert!(text.contains("event: message_stop"), "{text}");

    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-chat","input":"hi","stream":true})).await;
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("event: response.created"), "{text}");
    assert!(text.contains("response.output_text.delta"), "{text}");
    assert!(text.contains("response.completed"), "{text}");
}

#[tokio::test]
async fn inbound_chat_endpoint_nonstream_and_stream() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    // Chat 入站 -> Chat 上游
    let resp = post_json(
        &proxy,
        "/v1/chat/completions",
        json!({"model":"m-chat","messages":[{"role":"system","content":"be brief"},{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["choices"][0]["message"]["content"], "hello-chat");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");

    // Chat 入站 -> Responses 上游（非流式）
    let resp = post_json(
        &proxy,
        "/v1/chat/completions",
        json!({"model":"m-resp","max_tokens":32,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "hello");

    // Chat 入站流式 -> Responses 上游
    let resp = post_json(
        &proxy,
        "/v1/chat/completions",
        json!({"model":"m-resp","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("\"object\":\"chat.completion.chunk\""), "{text}");
    assert!(text.contains("\"content\":\"hello\""), "{text}");
    assert!(text.contains("\"finish_reason\":\"stop\""), "{text}");
    assert!(text.contains("[DONE]"), "{text}");

    // 未知模型 -> 404 model_not_found
    let resp = post_json(
        &proxy,
        "/v1/chat/completions",
        json!({"model":"nope","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(resp.status(), 404);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "model_not_found");

    // 未授权 -> 401
    let resp = http()
        .post(url(&proxy, "/v1/chat/completions"))
        .json(&json!({"model":"m-chat","messages":[{"role":"user","content":"hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn failover_429_cools_bad_account() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: bad-key
        max_concurrency: 1
      - name: Go-2
        api_key: good-key
        max_concurrency: 1
"#
    );
    let routes = r#"  m-fail:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-fail");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-fail","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-2");

    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-fail","input":"hi again"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-2");
    let overview: Value = http()
        .get(url(&proxy, "/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let go1 = overview["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Go-1")
        .unwrap();
    assert_eq!(go1["state"], "cooldown", "{go1}");
}

#[tokio::test]
async fn affinity_compact_rebalance_once() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
      - name: Go-2
        api_key: good-key-2
        max_concurrency: 2
      - name: Go-3
        api_key: good-key-3
        max_concurrency: 2
"#
    );
    let routes = r#"  m-ok:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-ok");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();
    let send = |agent: &'static str, compact: bool| {
        let c = client.clone();
        let u = url(&proxy, "/v1/responses");
        async move {
            let mut req = c
                .post(u)
                .bearer_auth("test-key")
                .header("x-pool-agent", agent)
                .json(&json!({"model":"m-ok","input":"hi"}));
            if compact {
                req = req.header("x-pool-compact", "1");
            }
            let resp = req.send().await.unwrap();
            assert_eq!(resp.status(), 200);
            resp.headers()["x-tierbend-account"].to_str().unwrap().to_string()
        }
    };
    let a1 = send("agent-affinity", false).await;
    let a2 = send("agent-affinity", false).await;
    assert_eq!(a1, a2, "绑定应命中同一账号");
    let a3 = send("agent-affinity", true).await;
    assert_eq!(a3, a1, "压缩轮仍留在原账号");
    let a4 = send("agent-affinity", false).await;
    assert_ne!(a4, a1, "压缩后的下一条请求应一次性重排到其他账号");
    let a5 = send("agent-affinity", false).await;
    assert_eq!(a5, a4, "重排后的新绑定应保持");
}

#[tokio::test]
async fn rate_limit_overflows_to_other_account() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: rate
    wire: responses
    base_url: http://127.0.0.1:{fake}/rate/v1
    auth: bearer
    accounts:
      - name: R-1
        api_key: good-key-1
        max_concurrency: 2
        rate_limit: {{rpm: 1}}
      - name: R-2
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let routes = r#"  m-rate:
    - {provider: rate, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-rate");
    let proxy = spawn_proxy(&cfg).await;
    let resp1 = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-agent", "rate-a")
        .json(&json!({"model":"m-rate","input":"hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp1.status(), 200);
    let acc1 = resp1.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    let resp2 = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-agent", "rate-b")
        .json(&json!({"model":"m-rate","input":"hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 200);
    let acc2 = resp2.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    assert_ne!(acc1, acc2, "R-1 的 rpm 桶耗尽后应溢出到 R-2");
}

#[tokio::test]
async fn quota_affinity_then_hard_migration() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: quota
    wire: responses
    base_url: http://127.0.0.1:{fake}/quota/v1
    auth: bearer
    accounts:
      - name: Q-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 1400
          period_seconds: 604800
      - name: Q-2
        api_key: good-key-2
        max_concurrency: 2
        quota:
          limit: 1000000
          period_seconds: 604800
"#
    );
    let pricing = r#"
pricing:
  unit: 额度点
  default:
    input_per_million: 1000000
    output_per_million: 0
    cache_read_per_million: 0
    cache_create_per_million: 0
"#;
    let routes = r#"  m-quota:
    - {provider: quota, upstream_model: quota-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, pricing, "m-quota");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();
    let send = |agent: &'static str| {
        let c = client.clone();
        let u = url(&proxy, "/v1/responses");
        async move {
            let resp = c
                .post(u)
                .bearer_auth("test-key")
                .header("x-pool-agent", agent)
                .json(&json!({"model":"m-quota","input":"hi"}))
                .send()
                .await
                .unwrap();
            (
                resp.status(),
                resp.headers()
                    .get("x-tierbend-account")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string(),
            )
        }
    };
    let (s1, a1) = send("quota-agent").await;
    assert_eq!(s1, 200);
    assert_eq!(a1, "Q-1");
    let (s2, a2) = send("quota-agent").await;
    assert_eq!(s2, 200);
    assert_eq!(a2, "Q-1");
    let (s3, a3) = send("quota-agent").await;
    assert_eq!(s3, 200);
    assert_eq!(a3, "Q-2");
}

#[tokio::test]
async fn progress_sync_prefers_behind_pool() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: quota
    wire: responses
    base_url: http://127.0.0.1:{fake}/quota/v1
    auth: bearer
    accounts:
      - name: P-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 1000000
          period_seconds: 604800
      - name: P-2
        api_key: good-key-2
        max_concurrency: 2
        quota:
          limit: 1000000
          period_seconds: 604800
"#
    );
    let pricing = r#"
pricing:
  unit: 额度点
  default:
    input_per_million: 1000000
    output_per_million: 0
    cache_read_per_million: 0
    cache_create_per_million: 0
"#;
    let routes = r#"  m-quota:
    - {provider: quota, upstream_model: quota-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, pricing, "m-quota");
    let proxy = spawn_proxy(&cfg).await;
    let resp1 = post_json(&proxy, "/v1/responses", json!({"model":"m-quota","input":"one"})).await;
    assert_eq!(resp1.status(), 200);
    let a1 = resp1.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    let resp2 = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-agent", "other-session")
        .json(&json!({"model":"m-quota","input":"two"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), 200);
    let a2 = resp2.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    assert_ne!(a1, a2, "相同容量下应选择进度更落后的池子");
}

#[tokio::test]
async fn quota_calibration_observe_updates_coefficient() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: quota
    wire: responses
    base_url: http://127.0.0.1:{fake}/quota/v1
    auth: bearer
    accounts:
      - name: C-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 10000
          period_seconds: 604800
"#
    );
    let pricing = r#"
pricing:
  unit: 额度点
  default:
    input_per_million: 1000000
    output_per_million: 0
    cache_read_per_million: 0
    cache_create_per_million: 0
"#;
    let routes = r#"  m-quota:
    - {provider: quota, upstream_model: quota-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, pricing, "m-quota");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-quota","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    let resp = http()
        .post(url(&proxy, "/api/quota/observe"))
        .json(&json!({"account":"C-1","used":500.0}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    let k = body["calibration"]["k"].as_f64().unwrap();
    assert!((k - 0.5).abs() < 1e-9, "k={k}");
    let ratio = body["quota"]["used_ratio"].as_f64().unwrap();
    assert!((ratio - 0.05).abs() < 1e-9, "ratio={ratio}");
    assert_eq!(body["quota"]["calibrated"], true);
}

#[tokio::test]
async fn usage_api_buckets_and_monthly_progress() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: quota
    wire: responses
    base_url: http://127.0.0.1:{fake}/quota/v1
    auth: bearer
    accounts:
      - name: U-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 10000
          period_seconds: 2592000
      - name: U-2
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let pricing = r#"
pricing:
  unit: 额度点
  default:
    input_per_million: 1000000
    output_per_million: 0
    cache_read_per_million: 0
    cache_create_per_million: 0
"#;
    let routes = r#"  m-quota:
    - {provider: quota, upstream_model: quota-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, pricing, "m-quota");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-quota","input":"hi"})).await;
    assert_eq!(resp.status(), 200);

    let today: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(today["buckets"].as_array().unwrap().len(), 24);
    let bucket_requests: i64 = today["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["total"]["requests"].as_i64().unwrap_or(0))
        .sum();
    assert_eq!(bucket_requests, 1);
    assert_eq!(today["summary"]["requests"], 1);
    assert_eq!(today["summary"]["tokens"], 1000);
    let monthly = &today["monthly"];
    assert!(monthly["capacity_units"].as_f64().unwrap() > 0.0);
    let acc = monthly["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "U-1")
        .unwrap();
    assert_eq!(acc["metered"], true);
    assert!(acc["progress"].as_f64().unwrap() > 0.0);
    assert_eq!(monthly["trend"].as_array().unwrap().len(), 6);

    let week: Value = http()
        .get(url(&proxy, "/api/usage?range=7d"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(week["buckets"].as_array().unwrap().len(), 7);
    let all: Value = http()
        .get(url(&proxy, "/api/usage?range=all"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!all["buckets"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn provider_edit_persists_and_hot_reloads() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();

    // 修改 go 供应商：新增 Go-2 账号并新增一条路由 m-added
    let edit = json!({
        "wire": "responses",
        "base_url": format!("http://127.0.0.1:{fake}/go/v1"),
        "auth": "bearer",
        "proxy": "direct",
        "accounts": [
            {"name": "Go-1", "max_concurrency": 3, "quota_limit": 5000, "quota_period_seconds": 604800},
            {"name": "Go-2", "api_key": "good-key-2", "max_concurrency": 1, "quota_limit": 0}
        ],
        "routes": [{"alias": "m-added", "upstream_model": "upstream-ok"}]
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&edit)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());

    // 思考强度档位可保存、热重载并从 /api/config 返回；未知档位被拒绝
    let levels_edit = json!({
        "wire": "responses",
        "base_url": format!("http://127.0.0.1:{fake}/go/v1"),
        "auth": "bearer",
        "reasoning_effort_levels": ["max", "low", "high"],
        "default_reasoning_effort": "low",
        "accounts": [{"name": "Go-1", "max_concurrency": 3}, {"name": "Go-2", "max_concurrency": 1}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&levels_edit)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    let go = cfg_now["providers"].as_array().unwrap().iter().find(|p| p["name"] == "go").unwrap();
    assert_eq!(go["reasoning_effort_levels"], json!(["low", "high", "max"]), "{go}");
    assert_eq!(go["effective_reasoning_effort_levels"], json!(["low", "high", "max"]), "{go}");
    assert_eq!(go["default_reasoning_effort"], "low", "{go}");
    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("reasoning_effort_levels"), "{saved}");
    assert!(saved.contains("default_reasoning_effort"), "{saved}");
    let bad = json!({
        "wire": "responses",
        "base_url": format!("http://127.0.0.1:{fake}/go/v1"),
        "auth": "bearer",
        "reasoning_effort_levels": ["turbo"],
        "accounts": [{"name": "Go-1", "max_concurrency": 3}, {"name": "Go-2", "max_concurrency": 1}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&bad)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "{}", resp.text().await.unwrap());

    // 热重载后模型清单包含新路由
    let models: Value = client
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(ids.contains(&"m-added"), "{ids:?}");

    // 新账号可被调度
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-added","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    let acc = resp.headers()["x-tierbend-account"].to_str().unwrap().to_string();
    assert!(acc == "Go-1" || acc == "Go-2", "acc={acc}");

    // 配置已落盘且密钥保留在 account 配置里（不在响应里回显）
    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("Go-2"), "{saved}");
    assert!(saved.contains("m-added"), "{saved}");
    assert!(saved.contains("quota"), "{saved}");

    // 不存在的供应商 -> 400/404 类错误（由配置校验返回 400）
    let resp = client
        .put(url(&proxy, "/api/providers/nope"))
        .json(&json!({"base_url":"http://x", "accounts":[{"name":"a"}]}))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_client_error());

    // 网络代理设置可编辑并热重载
    let resp = client
        .put(url(&proxy, "/api/network"))
        .json(&json!({
            "mode": "manual",
            "url": "http://127.0.0.1:7890",
            "candidates": ["http://127.0.0.1:7890"],
            "ports": [7890, 7897],
            "probe_url": "https://example.com/health",
            "failure_probe_debounce_seconds": 7,
            "probe_timeout_seconds": 0.8
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_resp: Value = client
        .get(url(&proxy, "/api/network"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_resp["settings"]["mode"], "manual");
    assert_eq!(cfg_resp["settings"]["url"], "http://127.0.0.1:7890");
    assert_eq!(cfg_resp["settings"]["probe_url"], "https://example.com/health");
    assert_eq!(cfg_resp["settings"]["failure_probe_debounce_seconds"], 7);
    assert!(cfg_resp["proxy"]["state"].is_string(), "{cfg_resp}");
    assert!(cfg_resp["providers"].is_array(), "{cfg_resp}");

    // 手动检测端点：立即探测并返回全局状态（此处代理未监听 -> down）
    let probe_resp: Value = client
        .post(url(&proxy, "/api/network/probe"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe_resp["ok"], true, "{probe_resp}");
    assert!(probe_resp["proxy"]["state"].is_string(), "{probe_resp}");
}

#[tokio::test]
async fn provider_create_appends_accounts_and_resolves_duplicate_names() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();
    let base_url = format!("http://127.0.0.1:{fake}/go/v1");

    // 第一次添加：记录 billing_mode/preset 并创建 supplier 账号
    let first = json!({
        "name": "goish",
        "wire": "responses",
        "base_url": base_url,
        "auth": "bearer",
        "billing_mode": "plan",
        "preset": "opencode-go",
        "accounts": [{"name": "Goish-1", "api_key": "goish-key-1", "max_concurrency": 2}],
        "routes": [{"alias": "m-goish", "upstream_model": "upstream-ok"}]
    });
    let resp = client
        .post(url(&proxy, "/api/providers"))
        .json(&first)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let created: Value = resp.json().await.unwrap();
    assert_eq!(created["appended"], false, "{created}");
    assert_eq!(created["added_accounts"], json!(["Goish-1"]), "{created}");

    // 第二次添加同名供应商（不同键）：追加账号而不是覆盖；重名按顺序递增 Goish-1 -> Goish-2
    let second = json!({
        "name": "goish",
        "wire": "responses",
        "base_url": base_url,
        "auth": "bearer",
        "accounts": [{"name": "Goish-1", "api_key": "goish-key-2", "max_concurrency": 3}],
        "routes": [{"alias": "m-goish", "upstream_model": "upstream-other"}]
    });
    let resp = client
        .post(url(&proxy, "/api/providers"))
        .json(&second)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let appended: Value = resp.json().await.unwrap();
    assert_eq!(appended["appended"], true, "{appended}");
    assert_eq!(appended["added_accounts"], json!(["Goish-2"]), "{appended}");

    let cfg_now: Value = client
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p = cfg_now["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "goish")
        .unwrap();
    assert_eq!(p["billing_mode"], "plan", "{p}");
    assert_eq!(p["preset"], "opencode-go", "{p}");
    assert_eq!(p["base_url"], base_url, "{p}");
    let names: Vec<&str> = p["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str())
        .collect();
    assert_eq!(names, vec!["Goish-1", "Goish-2"], "{p}");
    let route = cfg_now["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["alias"] == "m-goish")
        .unwrap();
    assert_eq!(route["targets"][0]["upstream_model"], "upstream-ok", "{route}");
    assert!(
        route["targets"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["upstream_model"] != "upstream-other"),
        "追加账号不应改写已有路由：{route}"
    );

}

#[tokio::test]
async fn opencode_billing_modes_and_preset_options() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();

    // 预设列表：OpenCode 同时提供 套餐 / 余额 两种计费选项
    let presets: Value = client
        .get(url(&proxy, "/api/presets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let opencode = presets["presets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "opencode-go")
        .unwrap();
    let options = opencode["billing_options"].as_array().unwrap();
    assert_eq!(options.len(), 2, "{opencode}");
    assert_eq!(options[0]["id"], "plan", "{opencode}");
    assert_eq!(options[1]["id"], "balance", "{opencode}");
    assert_eq!(
        options[0]["base_url"], "https://opencode.ai/zen/go/v1",
        "{opencode}"
    );
    assert_eq!(
        options[1]["base_url"],
        "https://opencode.ai/inference/openai/v1",
        "{opencode}"
    );
    assert_eq!(opencode["name"], "OpenCode", "{opencode}");

    // 余额模式：即使 base_url 指向 /zen/go，显式 billing_mode=balance 也覆盖自动推断
    let edit = json!({
        "wire": "responses",
        "base_url": "https://opencode.ai/zen/go/v1",
        "usage_url": "",
        "auth": "bearer",
        "billing_mode": "balance",
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&edit)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let go = cfg_now["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "go")
        .unwrap();
    assert_eq!(go["billing_mode"], "balance", "{go}");

    // 无效计费方式被拒绝
    let bad = json!({
        "wire": "responses",
        "base_url": "https://opencode.ai/zen/go/v1",
        "auth": "bearer",
        "billing_mode": "credits",
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&bad)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    // 清空 billing_mode 后回到按地址推断（/zen/go -> plan）
    let clear = json!({
        "wire": "responses",
        "base_url": "https://opencode.ai/zen/go/v1",
        "auth": "bearer",
        "billing_mode": "",
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": []
    });
    let resp = client
        .put(url(&proxy, "/api/providers/go"))
        .json(&clear)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let go = cfg_now["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "go")
        .unwrap();
    assert_eq!(go["billing_mode"], "plan", "{go}");
}

#[tokio::test]
async fn claude_code_injection_cleans_conflicting_env_and_restores() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let claude_dir = home.join(".claude");
    std::fs::create_dir_all(&claude_dir).unwrap();
    let original = r#"{"model":"claude-haiku-5-5","primaryModel":"claude-sonnet-5","env":{"ANTHROPIC_API_KEY":"sk-old","ANTHROPIC_CUSTOM_HEADERS":"X-Old: 1","ANTHROPIC_BEDROCK_BASE_URL":"https://bedrock.example","KEEP":"1"}}"#;
    std::fs::write(claude_dir.join("settings.json"), original).unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(tmp.path().join("local"))
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));

    runtime.enable(&cfg, "claude-code", None).unwrap();
    let injected: Value =
        serde_json::from_str(&std::fs::read_to_string(claude_dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(injected["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:0");
    assert_eq!(injected["env"]["ANTHROPIC_AUTH_TOKEN"], "test-key");
    assert_eq!(injected["env"]["ANTHROPIC_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(injected["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(injected["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(injected["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    assert_eq!(injected["env"]["CLAUDE_CODE_AUTO_MODE_SERVER"], "0");
    assert_eq!(injected["modelPicker"]["replaceBuiltInOptions"], true);
    assert_eq!(injected["modelPicker"]["options"].as_array().unwrap().len(), 1);
    assert_eq!(injected["modelPicker"]["options"][0]["model"], "haiku");
    assert_eq!(injected["modelPicker"]["options"][0]["label"], "Haiku · m-resp");
    assert!(injected["modelPicker"]["options"][0]["description"]
        .as_str()
        .unwrap()
        .contains("Tierbend"));
    assert_eq!(injected["env"]["KEEP"], "1");
    assert!(injected.get("model").is_none(), "{injected}");
    assert!(injected.get("primaryModel").is_none(), "{injected}");
    assert!(injected["env"].get("ANTHROPIC_API_KEY").is_none(), "{injected}");
    assert!(injected["env"].get("ANTHROPIC_CUSTOM_HEADERS").is_none(), "{injected}");

    runtime.disable("claude-code").unwrap();
    assert_eq!(
        std::fs::read_to_string(claude_dir.join("settings.json")).unwrap(),
        original
    );
}

#[tokio::test]
async fn agent_injection_roundtrip_with_temp_home() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Read"]},"env":{"KEEP":"1"}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".codex/config.toml"),
        "approval_policy = \"on-request\"\n",
    )
    .unwrap();
    let localappdata = tmp.path().join("localappdata");
    std::fs::create_dir_all(localappdata.join("Claude-3p/configLibrary")).unwrap();
    std::fs::write(
        localappdata.join("Claude-3p/configLibrary/_meta.json"),
        r#"{"appliedId":"other","entries":[{"id":"other","name":"Other"}]}"#,
    )
    .unwrap();
    std::fs::write(
        localappdata.join("Claude-3p/claude_desktop_config.json"),
        r#"{"deploymentMode":"1p","keep":true}"#,
    )
    .unwrap();
    std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
    std::fs::write(home.join(".gemini/config/config.json"), r#"{"keep":1}"#).unwrap();

    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key
        max_concurrency: 1
"#,
        r#"  m-main:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-main",
    );
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));

    let cards = runtime.cards();
    assert!(cards.iter().any(|c| c.id == "claude-code"));
    assert!(cards.iter().any(|c| c.id == "codex"));
    assert!(cards.iter().any(|c| c.id == "claude-desktop"));
    assert!(cards.iter().any(|c| c.id == "antigravity"));
    assert!(cards.iter().all(|c| !c.enabled));

    // Claude Code：注入并保留旧字段
    runtime.enable(&cfg, "claude-code", None).unwrap();
    let claude_text = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    let claude: Value = serde_json::from_str(&claude_text).unwrap();
    assert_eq!(claude["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:0");
    assert_eq!(claude["env"]["ANTHROPIC_AUTH_TOKEN"], "test-key");
    assert_eq!(claude["env"]["ANTHROPIC_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(claude["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(claude["env"]["ANTHROPIC_SMALL_FAST_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(claude["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"], "m-main");
    assert_eq!(claude["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(claude["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    assert_eq!(claude["env"]["CLAUDE_CODE_AUTO_MODE_SERVER"], "0");
    assert!(claude["env"].get("ANTHROPIC_DEFAULT_SONNET_MODEL").is_none(), "{claude}");
    assert!(claude["env"].get("ANTHROPIC_DEFAULT_OPUS_MODEL").is_none(), "{claude}");
    assert!(claude["env"].get("ANTHROPIC_DEFAULT_FABLE_MODEL").is_none(), "{claude}");
    assert_eq!(claude["env"]["KEEP"], "1");
    assert_eq!(claude["permissions"]["allow"][0], "Read");
    assert!(home.join(".claude.json").is_file());
    assert!(runtime.cards().iter().find(|c| c.id == "claude-code").unwrap().enabled);

    // 重复启用保持幂等并更新新字段
    runtime.enable(&cfg, "claude-code", Some("m-main")).unwrap();
    let claude_again: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!(claude_again["env"]["ANTHROPIC_MODEL"], "claude-haiku-5-5[1m]");

    // Codex：整体代理；主模型保持 ChatGPT 官方登录（openai_base_url 指向本机网关），池内模型发布到目录
    runtime.enable(&cfg, "codex", None).unwrap();
    let codex_text = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex_text.contains("openai_base_url = \"http://127.0.0.1:0/v1\""), "{codex_text}");
    assert!(codex_text.contains("model_catalog_json ="), "{codex_text}");
    assert!(codex_text.contains("tierbend-model-catalog.json"), "{codex_text}");
    assert!(codex_text.contains("default_subagent_model = \"m-main\""), "{codex_text}");
    assert!(!codex_text.contains("model_provider ="), "{codex_text}");
    assert!(codex_text.contains("approval_policy"), "{codex_text}");
    let codex_catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".codex/tierbend-model-catalog.json")).unwrap(),
    )
    .unwrap();
    let catalog_models = codex_catalog["models"].as_array().unwrap();
    assert_eq!(catalog_models[0]["slug"], "m-main");
    assert_eq!(catalog_models[0]["context_window"], 1_000_000);
    assert_eq!(catalog_models[0]["multi_agent_version"], "v1");

    // 关闭：恢复原文件、删除新增文件
    runtime.disable("claude-code").unwrap();
    let restored_claude = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    assert_eq!(
        restored_claude,
        r#"{"permissions":{"allow":["Read"]},"env":{"KEEP":"1"}}"#
    );
    assert!(!home.join(".claude.json").exists());
    runtime.disable("codex").unwrap();
    let restored_codex = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert_eq!(restored_codex, "approval_policy = \"on-request\"\n");
    assert!(!home.join(".codex/tierbend-model-catalog.json").exists());

    // Claude Desktop：profile + _meta 追加 + deploymentMode，关闭后恢复
    runtime.enable(&cfg, "claude-desktop", None).unwrap();
    let desktop_profile = format!(
        "Claude-3p/configLibrary/{}.json",
        tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID
    );
    let profile: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join(&desktop_profile)).unwrap(),
    )
    .unwrap();
    assert_eq!(profile["inferenceProvider"], "gateway");
    assert_eq!(profile["inferenceGatewayBaseUrl"], "http://127.0.0.1:0");
    assert_eq!(profile["inferenceGatewayApiKey"], "test-key");
    let inference_models = profile["inferenceModels"].as_array().expect("desktop inferenceModels");
    assert_eq!(inference_models.len(), 1);
    assert_eq!(inference_models[0]["labelOverride"], "m-main");
    let desktop_model_id = inference_models[0]["name"].as_str().unwrap();
    assert!(desktop_model_id.starts_with("claude-haiku-"), "{desktop_model_id}");
    assert_eq!(desktop_model_id, tierbend::agents::claude_desktop_model_id("m-main", "claude-haiku-5-5"));
    let meta: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join("Claude-3p/configLibrary/_meta.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["appliedId"], tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID);
    let entries = meta["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries
        .iter()
        .any(|e| e["id"] == tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID));
    let desktop_cfg: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join("Claude-3p/claude_desktop_config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(desktop_cfg["deploymentMode"], "3p");
    assert_eq!(desktop_cfg["keep"], true);
    assert!(localappdata.join("Claude/claude_desktop_config.json").is_file());
    runtime.disable("claude-desktop").unwrap();
    assert_eq!(
        std::fs::read_to_string(localappdata.join("Claude-3p/configLibrary/_meta.json")).unwrap(),
        r#"{"appliedId":"other","entries":[{"id":"other","name":"Other"}]}"#
    );
    assert_eq!(
        std::fs::read_to_string(localappdata.join("Claude-3p/claude_desktop_config.json")).unwrap(),
        r#"{"deploymentMode":"1p","keep":true}"#
    );
    assert!(!localappdata.join(&desktop_profile).exists());
    assert!(!localappdata.join("Claude-3p/configLibrary/tierbend.json").exists());
    assert!(!localappdata.join("Claude/claude_desktop_config.json").exists());

    // Antigravity：gateway 注入与恢复
    runtime.enable(&cfg, "antigravity", None).unwrap();
    let agy: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".gemini/config/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(agy["gateway"]["enabled"], true);
    assert_eq!(agy["gateway"]["url"], "http://127.0.0.1:0");
    assert_eq!(agy["gateway"]["apiKey"], "test-key");
    assert_eq!(agy["gateway"]["wireProtocol"], "openai");
    assert_eq!(agy["models"]["defaultModelId"], "m-main");
    let agy_models = agy["models"]["list"].as_array().unwrap();
    assert!(agy_models.iter().any(|m| m["modelId"] == "m-main"));
    assert!(agy_models.iter().all(|m| m["maxTokens"] == 1_000_000 && m["maxOutputTokens"] == 1_000_000), "{agy}");
    assert_eq!(agy["keep"], 1);
    runtime.disable("antigravity").unwrap();
    assert_eq!(
        std::fs::read_to_string(home.join(".gemini/config/config.json")).unwrap(),
        r#"{"keep":1}"#
    );
    assert!(runtime.cards().iter().all(|c| !c.enabled));
}

#[tokio::test]
async fn duplicate_keys_warning_and_monthly_capacity_dedupe() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: shared-key
        max_concurrency: 1
        quota:
          limit: 1000
          period_seconds: 2592000
      - name: Go-2
        api_key: shared-key
        max_concurrency: 1
        quota:
          limit: 1000
          period_seconds: 2592000
      - name: Go-3
        api_key: good-key-3
        max_concurrency: 1
        quota:
          limit: 1000
          period_seconds: 2592000
"#
    );
    let routes = r#"  m-ok:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-ok");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-ok","input":"hi"})).await;
    assert_eq!(resp.status(), 200);

    let overview: Value = http()
        .get(url(&proxy, "/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dups = overview["warnings"]["duplicate_keys"].as_array().unwrap();
    assert_eq!(dups.len(), 1, "{overview}");
    let names: Vec<&str> = dups[0]["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str())
        .collect();
    assert!(names.contains(&"Go-1") && names.contains(&"Go-2"));
    assert!(!names.contains(&"Go-3"));

    let usage: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let monthly = &usage["monthly"];
    // 三个账号都配了 1000 月额度：共享密钥的 Go-2 只复用 Go-1 的容量，总容量按 2 份额度计。
    let cap = monthly["capacity_units"].as_f64().unwrap();
    assert!((cap - 2000.0).abs() < 1e-6, "capacity={cap}");
    let go2 = monthly["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Go-2")
        .unwrap();
    assert_eq!(go2["shared_quota_with"], "Go-1");
}

// ---------------- 代理自动探测 ----------------

async fn start_http_proxy_stub() -> u16 {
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

fn local_non_loopback_ip() -> Option<std::net::IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if ip.is_loopback() {
        None
    } else {
        Some(ip)
    }
}

#[tokio::test]
async fn proxy_auto_falls_back_to_local_proxy() {
    let proxy_port = start_http_proxy_stub().await;
    let yaml = format!(
        r#"
server:
  host: 127.0.0.1
  port: 0
  client_keys: [test-key]
  db_path: test.db
  max_inflight: 64
pool:
  strategy: progress
  max_attempts: 1
  queue_timeout_seconds: 2
network:
  proxy:
    mode: manual
    candidates: ["http://127.0.0.1:{proxy_port}"]
    probe_url: "http://192.0.2.1:9/v1"
    failure_probe_debounce_seconds: 0
    probe_timeout_seconds: 0.3
providers:
  - name: remote
    wire: responses
    base_url: http://192.0.2.1:9/v1
    auth: bearer
    accounts:
      - name: R-1
        api_key: good-key-1
        max_concurrency: 1
routes:
  m-remote:
    - {{provider: remote, upstream_model: upstream-ok, priority: 1}}
"#
    );
    let proxy = spawn_proxy(&yaml).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-remote","input":"hi"})).await;
    assert_eq!(resp.status(), 200, "直连不可用时应自动走本地代理");
    let path = resp.headers()["x-tierbend-path"].to_str().unwrap().to_string();
    assert!(path.starts_with("proxy:"), "path={path}");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello");
}

#[tokio::test]
async fn proxy_auto_prefers_direct_when_both_work() {
    let Some(ip) = local_non_loopback_ip() else {
        return;
    };
    let target_app = Router::new()
        .route("/v1", get(|| async { "ok" }))
        .route("/v1/responses", post(fake_responses))
        .route("/v1/chat/completions", post(fake_chat));
    let target_listener = match tokio::net::TcpListener::bind((ip, 0)).await {
        Ok(l) => l,
        Err(_) => return,
    };
    let target_port = target_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(target_listener, target_app).await;
    });
    let proxy_port = start_http_proxy_stub().await;
    let base = format!("http://{ip}:{target_port}/v1");
    let yaml = format!(
        r#"
server:
  host: 127.0.0.1
  port: 0
  client_keys: [test-key]
  db_path: test.db
  max_inflight: 64
pool:
  strategy: progress
  max_attempts: 1
  queue_timeout_seconds: 2
network:
  proxy:
    mode: manual
    candidates: ["http://127.0.0.1:{proxy_port}"]
    probe_url: "http://192.0.2.1:9/v1"
    failure_probe_debounce_seconds: 0
    probe_timeout_seconds: 1.0
providers:
  - name: remote
    wire: responses
    base_url: {base}
    auth: bearer
    accounts:
      - name: R-1
        api_key: good-key-1
        max_concurrency: 1
routes:
  m-remote:
    - {{provider: remote, upstream_model: upstream-ok, priority: 1}}
"#
    );
    let proxy = spawn_proxy(&yaml).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-remote","input":"hi"})).await;
    assert_eq!(resp.status(), 200, "直连可用时应直连成功");
    let path = resp.headers()["x-tierbend-path"].to_str().unwrap().to_string();
    assert_eq!(path, "direct", "直连与代理都通时应默认直连，而不是走代理");
}

#[test]
fn config_pool_rejects_official_login_and_disables_keyless_accounts() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let base = r#"
server:
  db_path: test.db
providers:
  - name: p
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: official
        max_concurrency: 1
routes:
  m:
    - {provider: p, upstream_model: upstream}
"#;
    // 官方账号登录字段不在 schema 中，直接拒绝
    let with_oauth = base.replace(
        "      - name: official\n        max_concurrency: 1",
        "      - name: official\n        oauth:\n          access_token: tok\n        max_concurrency: 1",
    );
    let err = config::load_with_text(&cfg_path, &with_oauth)
        .expect_err("official login field must be rejected")
        .to_string();
    assert!(err.to_lowercase().contains("oauth"), "{err}");

    // 无 API Key 的占位账号可加载但保持停用，不会进入调度池
    std::fs::write(&cfg_path, base).unwrap();
    let cfg = config::load_with_text(&cfg_path, base).unwrap();
    let state = server::AppState::new(Arc::new(cfg.clone())).unwrap();
    let snaps = state.pool.snapshot();
    let acc = snaps.iter().find(|a| a["name"] == "official").unwrap();
    assert_eq!(acc["state"], "disabled");

    // 面板保存时新增账号必须提供 API Key 或 key 环境变量
    let edit = tierbend::config_edit::ProviderEdit {
        name: "p".into(),
        accounts: Some(vec![tierbend::config_edit::AccountEdit {
            name: "new-acc".into(),
            ..Default::default()
        }]),
        ..Default::default()
    };
    let err = tierbend::config_edit::save_provider(&state.cfg, &edit)
        .expect_err("keyless account must be rejected on save")
        .to_string();
    assert!(err.contains("API Key"), "{err}");
}

#[tokio::test]
async fn quota_probe_opencode_go_and_usage_breakdown() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    usage_url: http://127.0.0.1:{fake}/go/v1/usage
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
        quota:
          limit: 100
          period_seconds: 604800
"#
    );
    let routes = r#"  m-quota:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-quota");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-quota","input":"hi"})).await;
    assert_eq!(resp.status(), 200);

    let suite: Value = http()
        .get(url(&proxy, "/api/quota"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let accounts = suite["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 1);
    let acc = &accounts[0];
    assert_eq!(acc["name"], "Go-1");
    assert_eq!(acc["source"], "live");
    let ws = acc["windows"].as_array().unwrap();
    assert_eq!(ws.len(), 3);
    assert_eq!(ws[0]["label"], "5 小时");
    assert!((ws[0]["percent"].as_f64().unwrap() - 25.0).abs() < 1e-6);
    assert!((ws[0]["limit"].as_f64().unwrap() - 12.0).abs() < 1e-9);
    assert!((ws[0]["used"].as_f64().unwrap() - 3.0).abs() < 1e-9);
    assert!(ws[0]["reset_in_seconds"].as_i64().unwrap() > 0);
    assert_eq!(ws[2]["status"], "ok");
    assert_eq!(suite["normalized"]["available"], false);

    let usage: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bd = &usage["breakdown"];
    assert_eq!(bd["providers"][0]["key"], "go");
    assert_eq!(bd["models"][0]["key"], "m-quota");
    assert_eq!(bd["apps"][0]["key"], "Responses");
    assert_eq!(bd["providers"][0]["requests"], 1);
    assert!((bd["providers"][0]["success_rate"].as_f64().unwrap() - 1.0).abs() < 1e-9);
    assert!(bd["providers"][0]["cost"].as_f64().unwrap() > 0.0);
    assert!(bd["providers"][0].get("speed_tps").is_some());
}


#[tokio::test]
async fn live_quota_hard_account_is_skipped_by_scheduler() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go2
    wire: responses
    base_url: http://127.0.0.1:{fake}/go2/v1
    usage_url: http://127.0.0.1:{fake}/go2/v1/usage
    auth: bearer
    accounts:
      - name: Go-A
        api_key: good-key-a
        max_concurrency: 2
  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    usage_url: http://127.0.0.1:{fake}/go/v1/usage
    auth: bearer
    accounts:
      - name: Go-B
        api_key: good-key-b
        max_concurrency: 2
"#
    );
    let routes = r#"  m-live:
    - {provider: go2, upstream_model: upstream-ok, priority: 1}
    - {provider: go, upstream_model: upstream-ok, priority: 2}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-live");
    let proxy = spawn_proxy(&cfg).await;
    // go2 的实时 5 小时窗口 100% 限流 → 即使 priority 更高也必须跳过，落到 go
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-live","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-B");

    // 页面额度与调度缓存同源：go2 显示实时窗口且从中可看出已耗尽
    let quota: Value = http().get(url(&proxy, "/api/quota")).send().await.unwrap().json().await.unwrap();
    let accs = quota["accounts"].as_array().unwrap();
    let a = accs.iter().find(|a| a["name"] == "Go-A").unwrap();
    assert_eq!(a["source"], "live");
    let rolling = &a["windows"][0];
    assert_eq!(rolling["key"], "rolling");
    assert!((rolling["percent"].as_f64().unwrap() - 100.0).abs() < 1e-6);
    assert_eq!(rolling["status"], "rate-limited");
}

#[test]
fn security_defaults_generate_secrets_and_validate_usage_url() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let yaml = r#"
server:
  client_keys: [sk-local-pool-please-change]
  dashboard_token: ""
providers:
  - name: p
    wire: responses
    base_url: https://api.example.com/v1
    usage_url: https://api.example.com/v1/usage
    auth: bearer
    accounts:
      - name: a
        api_key: good-key
routes:
  m:
    - {provider: p, upstream_model: upstream}
"#;
    std::fs::write(&cfg_path, yaml).unwrap();
    let cfg = config::load_with_text(&cfg_path, yaml).unwrap();
    let key = &cfg.server.client_keys[0];
    assert!(key.starts_with("sk-tb-"), "{key}");
    assert!(!key.contains("please-change"));
    assert!(key.len() >= 20);
    assert!(cfg.server.client_key_auto);
    assert!(cfg.server.dashboard_token_auto);
    assert!(cfg.server.dashboard_token.len() >= 16);

    // 持久化到 .tierbend/secrets.json，重启复用同一随机值
    let sidecar = cfg_path.parent().unwrap().join(".tierbend").join("secrets.json");
    assert!(sidecar.is_file());
    let again = config::load(&cfg_path).unwrap();
    assert_eq!(again.server.client_keys, cfg.server.client_keys);
    assert_eq!(again.server.dashboard_token, cfg.server.dashboard_token);

    // usage_url：https 与回环 http 允许；远端明文 http 拒绝
    assert!(config::validate_usage_url("https://api.example.com/usage").is_ok());
    assert!(config::validate_usage_url("http://127.0.0.1:8080/usage").is_ok());
    assert!(config::validate_usage_url("http://api.example.com/usage").is_err());
    let bad = yaml.replace(
        "usage_url: https://api.example.com/v1/usage",
        "usage_url: http://api.example.com/v1/usage",
    );
    let err = config::load_with_text(&cfg_path, &bad)
        .expect_err("non-loopback http usage_url must be rejected")
        .to_string();
    assert!(err.contains("usage_url"), "{err}");
}

#[tokio::test]
async fn admin_guard_requires_token_and_same_origin() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let client = http_no_admin();
    let base = format!("http://{}", proxy.addr);

    // 无口令 / 错口令 401
    let resp = client.get(url(&proxy, "/api/overview")).send().await.unwrap();
    assert_eq!(resp.status(), 401);
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // 正确口令 + 跨源 Origin → 403
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "test-admin")
        .header("origin", "http://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "test-admin")
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    // 正确口令 + 同源 Origin → 200
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "test-admin")
        .header("origin", base.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // 显式非法 Host（DNS rebinding）→ 403
    let resp = client
        .get(url(&proxy, "/api/overview"))
        .header("x-pool-token", "test-admin")
        .header("host", "evil.example:80")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}

#[tokio::test]
async fn provider_routes_replace_delete_backup_and_validation() {
    let fake = start_fake().await;
    let routes = r#"  m-shared:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
    - {provider: ds, upstream_model: upstream-chat, priority: 2}
  m-ds:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
"#;
    let cfg = base_cfg(&providers_go_ds(fake), routes, "", "m-shared");
    let proxy = spawn_proxy(&cfg).await;
    let client = http();

    // replace_routes=true 且 routes 为空：移除 go 在所有路由中的目标；m-shared 保留 ds，m-ds 保留
    let edit = json!({
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": [],
        "replace_routes": true
    });
    let resp = client.put(url(&proxy, "/api/providers/go")).json(&edit).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    let names: Vec<&str> = cfg_now["routes"].as_array().unwrap().iter().map(|r| r["alias"].as_str().unwrap()).collect();
    assert!(!names.contains(&"m-shared") || cfg_now["routes"].as_array().unwrap().iter().any(|r| r["alias"] == "m-shared" && r["targets"].as_array().unwrap().iter().all(|t| t["provider"] == "ds")));
    assert!(cfg_now["routes"].as_array().unwrap().iter().all(|r| r["targets"].as_array().unwrap().iter().all(|t| t["provider"] != "go")));

    // 原子写入的备份文件存在且新文件顶部带改写说明
    let backup = proxy.cfg_path.with_file_name("config.yaml.bak");
    assert!(backup.is_file(), "backup should exist");
    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("Tierbend 面板保存改写"), "{saved}");

    // 重新添加路由（带 priority）
    let edit = json!({
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": [{"alias": "m-new", "upstream_model": "upstream-ok", "priority": 3}],
        "replace_routes": true
    });
    let resp = client.put(url(&proxy, "/api/providers/go")).json(&edit).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    let new_route = cfg_now["routes"].as_array().unwrap().iter().find(|r| r["alias"] == "m-new").unwrap();
    assert_eq!(new_route["targets"][0]["provider"], "go");
    assert_eq!(new_route["targets"][0]["priority"], 3);

    // 非法路由行必须报错而不是静默丢弃
    let bad = json!({
        "accounts": [{"name": "Go-1", "max_concurrency": 2}],
        "routes": [{"alias": "", "upstream_model": "x"}],
        "replace_routes": true
    });
    let resp = client.put(url(&proxy, "/api/providers/go")).json(&bad).send().await.unwrap();
    assert_eq!(resp.status(), 400);
    let cfg_still: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    assert!(cfg_still["routes"].as_array().unwrap().iter().any(|r| r["alias"] == "m-new"));

    // 删除仍被路由引用的供应商：自动清理路由引用后成功
    let resp = client.delete(url(&proxy, "/api/providers/go")).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_after: Value = client.get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    assert!(cfg_after["providers"].as_array().unwrap().iter().all(|p| p["name"] != "go"));
    assert!(cfg_after["routes"].as_array().unwrap().iter().all(|r| r["alias"] != "m-new"));

    // 删除承载全部路由的最后一个供应商 → 拒绝
    let resp = client.delete(url(&proxy, "/api/providers/ds")).send().await.unwrap();
    assert_eq!(resp.status(), 400);
}

#[test]
fn agent_preview_confirm_conflict_and_force_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let settings = home.join(".claude/settings.json");
    std::fs::write(&settings, r#"{"env":{"KEEP":"1"}}"#).unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key
        max_concurrency: 1
"#,
        r#"  m-main:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-alt:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-main",
    );
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_localappdata(tmp.path().join("localappdata"))
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));

    // 预览不写文件，diff 中的真实 key 被脱敏
    let preview = runtime.preview(&cfg, "claude-code", None).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), r#"{"env":{"KEEP":"1"}}"#);
    let files = preview["files"].as_array().unwrap();
    let settings_file = files.iter().find(|f| f["path"].as_str().unwrap().ends_with("settings.json")).unwrap();
    assert_eq!(settings_file["action"], "modify");
    let diff = settings_file["diff"].as_str().unwrap();
    assert!(!diff.contains("test-key"), "api key must be masked in diff: {diff}");
    assert!(diff.contains("ANTHROPIC_BASE_URL"), "{diff}");

    // 每客户端模型选择：指定 m-alt 写入，显式空串清除回退默认 m-main
    let preview_alt = runtime.preview(&cfg, "claude-code", Some("m-alt")).unwrap();
    assert_eq!(preview_alt["model_selection"], "m-alt");
    assert_eq!(preview_alt["default_model"], "m-alt");
    runtime.enable(&cfg, "claude-code", Some("m-alt")).unwrap();
    let injected_alt: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(injected_alt["env"]["ANTHROPIC_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(injected_alt["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(injected_alt["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"], "m-alt");
    let card = runtime.cards().into_iter().find(|c| c.id == "claude-code").unwrap();
    assert_eq!(card.model.as_deref(), Some("m-alt"));
    runtime.enable(&cfg, "claude-code", Some("")).unwrap();
    let injected_default: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(injected_default["env"]["ANTHROPIC_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(injected_default["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"], "m-main");
    assert_eq!(runtime.cards().into_iter().find(|c| c.id == "claude-code").unwrap().model, None);
    assert!(runtime.enable(&cfg, "claude-code", Some("no-such-route")).is_err());

    // 确认写入后可读回
    runtime.enable(&cfg, "claude-code", None).unwrap();
    let injected = std::fs::read_to_string(&settings).unwrap();
    assert!(injected.contains("ANTHROPIC_BASE_URL"));

    // 用户接入后又改了文件：直接停用被拒绝，不覆盖用户修改
    let user_edited = injected.replace("\"KEEP\": \"1\"", "\"KEEP\": \"2\"");
    assert_ne!(user_edited, injected, "test must actually modify the injected file: {injected}");
    std::fs::write(&settings, &user_edited).unwrap();
    let err = runtime.disable("claude-code").expect_err("conflict must block restore");
    assert!(err.contains("修改"), "{err}");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), user_edited);

    // 停用预览报告冲突
    let dp = runtime.preview_disable("claude-code");
    assert!(dp["conflicts"].as_array().unwrap().iter().any(|p| p.as_str().unwrap().ends_with("settings.json")));

    // 强制恢复才写回原始快照
    runtime.disable_with("claude-code", true).unwrap();
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), r#"{"env":{"KEEP":"1"}}"#);
}

#[test]
fn codex_agent_injects_model_catalog_and_default_subagent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let codex_dir = home.join(".codex");
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::fs::write(
        codex_dir.join("models_cache.json"),
        r#"{"models":[{
            "slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra","description":"official","visibility":"list",
            "supported_in_api":true,"priority":1,"context_window":272000,"max_context_window":872000,
            "default_reasoning_level":"low","supported_reasoning_levels":[{"effort":"low","description":"low"}],
            "base_instructions":"You are Codex.","shell_type":"shell_command","multi_agent_version":"v2",
            "truncation_policy":{"limit":10000,"mode":"bytes"},"input_modalities":["text"],
            "additional_speed_tiers":[],"service_tiers":[],"availability_nux":null,"upgrade":null,
            "default_reasoning_summary":"none","support_verbosity":false,"experimental_supported_tools":[],
            "supports_reasoning_summaries":true,"supports_parallel_tool_calls":true
        }]}"#,
    )
    .unwrap();
    let config = codex_dir.join("config.toml");
    let original = "approval_policy = \"on-request\"
model = \"gpt-6.3-astra\"
model_provider = \"tierbend\"

[model_providers.tierbend]
name = \"Tierbend\"
base_url = \"http://127.0.0.1:1/v1\"
experimental_bearer_token = \"old\"

[agents]
max_threads = 4
default_subagent_model = \"old-model\"

[features]
multi_agent_v2 = true
respect_system_proxy = true
";
    std::fs::write(&config, original).unwrap();
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key
        max_concurrency: 1
"#,
        r#"  m-main:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-alt:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-main",
    );
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));

    // 预览包含 config.toml 与模型目录两个目标，且不写盘
    let preview = runtime.preview(&cfg, "codex", None).unwrap();
    let files = preview["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{preview}");
    assert!(files.iter().any(|f| f["path"].as_str().unwrap().ends_with("tierbend-model-catalog.json") && f["action"] == "create"));
    assert!(files.iter().any(|f| f["path"].as_str().unwrap().ends_with("config.toml") && f["action"] == "modify"));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original, "preview must not write");
    assert!(!codex_dir.join("tierbend-model-catalog.json").exists(), "preview must not write catalog");
    assert_eq!(preview["context_window"], 1_000_000);

    // 启用：清理旧的 model_provider / model_providers.tierbend / multi_agent_v2；主模型保留官方，子智能体用 m-alt
    runtime.enable(&cfg, "codex", Some("m-alt")).unwrap();
    let injected = std::fs::read_to_string(&config).unwrap();
    assert!(injected.contains("model = \"gpt-6.3-astra\""), "{injected}");
    assert!(!injected.contains("model_provider"), "{injected}");
    assert!(!injected.contains("[model_providers"), "{injected}");
    assert!(injected.contains("openai_base_url = \"http://127.0.0.1:0/v1\""), "{injected}");
    assert!(injected.contains("model_catalog_json =") && injected.contains("tierbend-model-catalog.json"), "{injected}");
    assert!(injected.contains("default_subagent_model = \"m-alt\""), "{injected}");
    assert!(injected.contains("max_threads = 4"), "existing [agents] keys must be preserved: {injected}");
    assert!(!injected.contains("multi_agent_v2"), "v2 feature overrides classic subagent catalog rows: {injected}");
    assert!(injected.contains("respect_system_proxy = true"), "other feature flags must be preserved: {injected}");
    assert!(injected.contains("approval_policy = \"on-request\""), "{injected}");
    let catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(codex_dir.join("tierbend-model-catalog.json")).unwrap(),
    )
    .unwrap();
    let models = catalog["models"].as_array().unwrap();
    let slugs: Vec<&str> = models.iter().map(|m| m["slug"].as_str().unwrap()).collect();
    assert_eq!(slugs, vec!["gpt-6.3-astra", "m-alt", "m-main"]);
    assert_eq!(models[0]["display_name"], "GPT-6.3-Astra");
    assert_eq!(models[0]["multi_agent_version"], "v1", "cross-provider subagents need classic tools");
    assert_eq!(models[0]["priority"], 1);
    for m in models {
        assert_eq!(m["visibility"], "list");
        assert_eq!(m["supported_in_api"], true);
        assert!(m["base_instructions"].as_str().is_some_and(|v| !v.is_empty()));
        assert_eq!(m["supports_reasoning_summaries"], true);
        assert!(m["supports_parallel_tool_calls"].is_boolean());
        assert_eq!(m["multi_agent_version"], "v1");
    }
    let pool_main = models.iter().find(|m| m["slug"] == "m-main").unwrap();
    assert_eq!(pool_main["context_window"], 1_000_000);
    assert_eq!(pool_main["max_context_window"], 1_000_000);
    // 未声明档位时保留兼容档位 low/high/max
    let default_levels: Vec<&str> = pool_main["supported_reasoning_levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["effort"].as_str().unwrap())
        .collect();
    assert_eq!(default_levels, vec!["low", "high", "max"]);

    // 再次预览为无变化
    let again = runtime.preview(&cfg, "codex", Some("m-alt")).unwrap();
    assert!(
        again["files"].as_array().unwrap().iter().all(|f| f["action"] == "noop"),
        "{again}"
    );

    // 停用恢复原始配置并删除生成的目录文件
    runtime.disable_with("codex", true).unwrap();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    assert!(!codex_dir.join("tierbend-model-catalog.json").exists());
}

#[tokio::test]
async fn codex_catalog_follows_provider_native_reasoning_levels() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    supports_reasoning_effort: true
    reasoning_effort_levels: [low, high, max]
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
  - name: ds
    wire: chat
    base_url: http://127.0.0.1:{fake}/ds/v1
    auth: bearer
    supports_reasoning_effort: false
    accounts:
      - name: DS-1
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let routes = r#"  deepseek:
    - {provider: go, upstream_model: deepseek-v4.1-flash, priority: 1}
  m-glotm:
    - {provider: ds, upstream_model: glm-4.6, priority: 1}
"#;
    let cfg_yaml = base_cfg(&providers, routes, "", "deepseek");
    let cfg_path = tmp.path().join("config.yaml");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    runtime.enable(&cfg, "codex", None).unwrap();
    let catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".codex/tierbend-model-catalog.json")).unwrap(),
    )
    .unwrap();
    let models = catalog["models"].as_array().unwrap();
    let deepseek = models.iter().find(|m| m["slug"] == "deepseek").unwrap();
    let levels: Vec<&str> = deepseek["supported_reasoning_levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["effort"].as_str().unwrap())
        .collect();
    assert_eq!(levels, vec!["low", "high", "max"]);
    assert_eq!(deepseek["default_reasoning_level"], "high");
    // 未声明原生档位的模型保留兼容档位 low/high/max
    let glm = models.iter().find(|m| m["slug"] == "m-glotm").unwrap();
    let glm_levels: Vec<&str> = glm["supported_reasoning_levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["effort"].as_str().unwrap())
        .collect();
    assert_eq!(glm_levels, vec!["low", "high", "max"]);
}

#[tokio::test]
async fn codex_official_requests_forward_directly_and_pool_models_schedule() {
    let _env_lock = official_base_test_lock().lock().await;
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".codex/auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"official-access-token","account_id":"acct-123","refresh_token":"r"}}"#,
    )
    .unwrap();
    let cfg_yaml = base_cfg(
        &providers_go_ds(fake),
        r#"  m-pool:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-pool",
    );
    let path = tmp.path().join("cfg.yaml");
    std::fs::write(&path, &cfg_yaml).unwrap();
    let cfg = config::load(&path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    std::env::set_var(
        "TIERBEND_CODEX_OFFICIAL_BASE",
        format!("http://127.0.0.1:{fake}/official"),
    );
    let no_admin = http_no_admin();

    // 官方主模型 JSON：带官方 token 经本机网关转发到官方上游（自动补 account id）
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["official"], true, "{body}");
    assert_eq!(body["auth"], "Bearer official-access-token", "{body}");
    assert_eq!(body["account"], "acct-123", "{body}");
    assert_eq!(body["model"], "gpt-6.3-astra", "{body}");

    // 官方 SSE 直接透传
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "main", "stream": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers()["content-type"].to_str().unwrap().contains("text/event-stream"));
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("\"official\":true") && sse.contains("gpt-6.3-astra"), "{sse}");

    // Codex sequential_cutoff 下官方上游只发 delta 时，转发层改写为逐段 done 以便流式显示思考
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({
            "model": "gpt-6.3-astra",
            "input": "main",
            "stream": true,
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("event: response.reasoning_summary_text.done"), "{sse}");
    assert!(sse.contains("\"text\":\"offi\"") && sse.contains("\"text\":\"cial\""), "{sse}");

    // 池内压缩产生的 Tierbend compaction 条目在官方转发前还原为摘要消息：
    // 否则官方后端会把 cmp_ 当自己的密文校验并报 could not be verified。
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({
            "model": "gpt-6.3-astra",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "earlier"}]},
                {"type": "compaction", "id": "cmp_pool_rewritten", "encrypted_content": "tierbend-compaction:v1
pool summary"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "continue"}]}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);
    // 官方自己签发的 compaction 密文保持原样可发送
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({
            "model": "gpt-6.3-astra",
            "input": [
                {"type": "compaction", "id": "cmp_official_keep", "encrypted_content": "gAAAA-official-opaque"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "continue"}]}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // 官方模型列表转发到官方 /models
    let resp = no_admin
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("official-access-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("gpt-6.3-astra"), "{text}");

    // 同一个官方 token 请求池内别名：进入池子调度
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "m-pool", "input": "subagent"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["model"], "upstream-ok");

    // 本地客户端 Key 不能借道官方模型；错误 token 被拒
    let resp = post_json(&proxy, "/v1/responses", json!({"model": "gpt-6.3-astra", "input": "x"})).await;
    assert_eq!(resp.status(), 404);
    let resp = no_admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("wrong-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // 官方请求保留到请求日志（codex-official，不进入池内账号/额度统计）；池内请求正常记录
    let logs: Value = http()
        .get(url(&proxy, "/api/requests?limit=50"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = logs["requests"].as_array().unwrap();
    let official: Vec<&Value> = rows
        .iter()
        .filter(|r| r["provider"] == "codex-official")
        .collect();
    assert_eq!(official.len(), 5, "{logs}");
    for row in &official {
        assert_eq!(row["route"], "gpt-6.3-astra", "{row}");
        assert_eq!(row["account"], "", "{row}");
        assert_eq!(row["path"], "official", "{row}");
        assert_eq!(row["status"], 200, "{row}");
        assert_eq!(row["weighted_units"].as_f64(), Some(0.0), "{row}");
        assert_eq!(row["cost"].as_f64(), Some(0.0), "{row}");
        assert_eq!(row["decision"], "official;network=direct", "{row}");
    }
    let pool: Vec<&Value> = rows.iter().filter(|r| r["route"] == "m-pool").collect();
    assert_eq!(pool.len(), 1, "{logs}");
    assert_eq!(pool[0]["account"], "Go-1", "{logs}");
    assert!(pool[0]["weighted_units"].as_f64().unwrap_or(0.0) > 0.0, "{logs}");

    std::env::remove_var("TIERBEND_CODEX_OFFICIAL_BASE");
}

#[tokio::test]
async fn codex_official_proxy_failure_then_open_proxy_retry_and_probe_cache() {
    let _env_lock = official_base_test_lock().lock().await;
    // 预留一个本地代理端口，但先不启动代理（模拟「没开代理」）
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = reserved.local_addr().unwrap().port();
    drop(reserved);

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".codex/auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"official-access-token","account_id":"acct-123","refresh_token":"r"}}"#,
    )
    .unwrap();
    let cfg_yaml = format!(
        r#"
server:
  host: 127.0.0.1
  port: 0
  client_keys: [test-key]
  dashboard_token: test-admin
  db_path: test.db
  default_model: m-pool
network:
  proxy:
    mode: manual
    url: "http://127.0.0.1:{proxy_port}"
    candidates: []
    ports: []
    probe_url: "http://192.0.2.1:9/probe"
    failure_probe_debounce_seconds: 0
    probe_timeout_seconds: 0.2
pool:
  strategy: progress
  max_attempts: 1
providers:
  - name: go
    wire: responses
    base_url: http://127.0.0.1:9/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 1
routes:
  m-pool:
    - {{provider: go, upstream_model: upstream-ok, priority: 1}}
"#
    );
    let path = tmp.path().join("cfg.yaml");
    std::fs::write(&path, &cfg_yaml).unwrap();
    let cfg = config::load(&path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    // 用本机非回环 IP 的未监听端口模拟“直连不可达”（连接立即被拒绝，测试不需要等超时）。
    let Some(ip) = local_non_loopback_ip() else {
        return;
    };
    let reserved_direct = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
    let direct_port = reserved_direct.local_addr().unwrap().port();
    drop(reserved_direct);
    let _env = OfficialBaseEnvGuard::set(&format!("http://{ip}:{direct_port}"));
    let client = http_no_admin();

    // 代理未开 + 直连不可达：第一次请求失败（502），但已经清掉失败缓存
    let resp = client
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 502, "{}", resp.text().await.unwrap());

    // 启动一个极简 HTTP 代理：GET 探测返回 200，POST /responses 直接返回官方 JSON，
    // GET /models 返回模型列表；probe_count 只统计非 /models 的 GET 探测。
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", proxy_port))
        .await
        .unwrap();
    let probe_count = Arc::new(AtomicUsize::new(0));
    let probe_count_task = Arc::clone(&probe_count);
    let proxy_task = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let probe_count = Arc::clone(&probe_count_task);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let first = head.lines().next().unwrap_or("").to_string();
                let (status, body) = if first.starts_with("POST ") {
                    (
                        "200 OK",
                        r#"{"id":"resp_ok","object":"response","status":"completed","model":"gpt-6.3-astra","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"official-ok"}]}],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}"#.to_string(),
                    )
                } else if first.contains("/models") {
                    (
                        "200 OK",
                        r#"{"models":[{"slug":"gpt-6.3-astra","display_name":"GPT-6.3-Astra"}]}"#.to_string(),
                    )
                } else {
                    probe_count.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "ok".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });

    // 打开代理后再次请求：立即重新探测并走代理成功
    let resp = client
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("official-access-token")
        .json(&json!({"model": "gpt-6.3-astra", "input": "main"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "completed", "{body}");
    assert_eq!(probe_count.load(Ordering::SeqCst), 1);

    // 缓存期内重复请求与 /models 复用同一代理路径，不再重复探测
    for _ in 0..2 {
        let resp = client
            .post(url(&proxy, "/v1/responses"))
            .bearer_auth("official-access-token")
            .json(&json!({"model": "gpt-6.3-astra", "input": "again"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    }
    let resp = client
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("official-access-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let text = resp.text().await.unwrap();
    assert!(text.contains("gpt-6.3-astra"), "{text}");
    assert_eq!(
        probe_count.load(Ordering::SeqCst),
        1,
        "缓存有效期内不应重复探测代理（包括 /models 共享缓存）"
    );
    proxy_task.abort();
}

#[tokio::test]
async fn attempts_csv_export_prune_and_deep_healthz() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: bad-key
        max_concurrency: 1
      - name: Go-2
        api_key: good-key
        max_concurrency: 1
"#
    );
    let routes = r#"  m-fail:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-fail");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-fail","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-2");

    let logs: Value = http().get(url(&proxy, "/api/requests?limit=5")).send().await.unwrap().json().await.unwrap();
    let row = &logs["requests"][0];
    assert_eq!(row["account"], "Go-2");
    let attempts = row["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{row}");
    assert_eq!(attempts[0]["account"], "Go-1");
    assert_eq!(attempts[0]["status"], 429);
    assert_eq!(attempts[1]["account"], "Go-2");
    assert_eq!(attempts[1]["status"], 200);

    // CSV 导出包含表头、尝试链和记录
    let csv_resp = http().get(url(&proxy, "/api/requests?format=csv&limit=10")).send().await.unwrap();
    assert_eq!(csv_resp.status(), 200);
    let ct = csv_resp.headers()["content-type"].to_str().unwrap().to_string();
    assert!(ct.contains("text/csv"), "{ct}");
    let csv = csv_resp.text().await.unwrap();
    assert!(csv.contains("attempts"), "{csv}");
    assert!(csv.contains("Go-2"), "{csv}");
    assert!(csv.contains("Bad") || csv.contains("Go-1"), "{csv}");

    // 深度健康检查
    let h: Value = http().get(url(&proxy, "/healthz")).send().await.unwrap().json().await.unwrap();
    assert_eq!(h["status"], "ok");
    assert_eq!(h["db"], "ok");
    assert_eq!(h["accounts"]["total"], 2);
    assert!(h["accounts"]["enabled"].as_u64().unwrap() >= 1);
    assert!(h["live_quota_accounts"].is_number());

    // 清理接口：keep_days=1 不删新记录；非法 keep_days 报错
    let resp = http().post(url(&proxy, "/api/maintenance/prune")).json(&json!({"keep_days": 1})).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let res: Value = resp.json().await.unwrap();
    assert_eq!(res["deleted"], 0);
    let resp = http().post(url(&proxy, "/api/maintenance/prune")).json(&json!({"keep_days": 0})).send().await.unwrap();
    assert_eq!(resp.status(), 400);
}


#[tokio::test]
async fn p1_default_model_translation_failover_overrides_and_decision() {
    let fake = start_fake().await;
    let providers = providers_go_ds(fake);
    // ds（chat）优先、go（responses）次选：web_search 工具无法翻译到 Chat，应故障转移到 go 直通
    let routes = r#"  m-fail:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
    - {provider: go, upstream_model: upstream-ok, priority: 2}
  m-ov:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
    - {provider: go, upstream_model: upstream-ok, priority: 2}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-fail");
    let proxy = spawn_proxy(&cfg).await;

    // 缺省模型回落到 default_model（m-fail）
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "default model fallback failed");
    assert_eq!(resp.headers()["x-tierbend-account"], "DS-1");

    // 翻译失败故障转移：第一候选 ds 翻译报错，第二候选 go 成功
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"model": "m-fail", "input": "hi", "tools": [{"type": "web_search"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "translation failure should fail over");
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
    let reason = resp.headers()["x-tierbend-reason"].to_str().unwrap().to_string();
    assert!(reason.contains("account=Go-1") && reason.contains("strategy="), "reason={reason}");
    let logs: Value = http().get(url(&proxy, "/api/requests?limit=1")).send().await.unwrap().json().await.unwrap();
    let row = &logs["requests"][0];
    let attempts = row["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2, "{row}");
    assert_eq!(attempts[0]["status"], 400, "{row}");
    assert!(attempts[0]["error"].as_str().unwrap().contains("web_search"), "{row}");
    assert_eq!(attempts[1]["account"], "Go-1");
    assert_eq!(attempts[1]["status"], 200);
    assert!(row["decision"].as_str().unwrap().contains("account=Go-1"), "{row}");

    // 请求级覆盖：强制 go（priority 2）忽略路由优先级；非法覆盖返回 400
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-account", "Go-1")
        .json(&json!({"model": "m-fail", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
    assert!(resp.headers()["x-tierbend-reason"].to_str().unwrap().starts_with("override=account:Go-1;"));

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-provider", "ds")
        .json(&json!({"model": "m-fail", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "DS-1");
    assert!(resp.headers()["x-tierbend-reason"].to_str().unwrap().starts_with("override=provider:ds;"));

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-account", "Nope")
        .json(&json!({"model": "m-fail", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-provider", "nope")
        .json(&json!({"model": "m-fail", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn p1_quota_strategy_prefers_more_remaining_and_balance_adapter() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go3
    wire: responses
    base_url: http://127.0.0.1:{fake}/go3/v1
    usage_url: http://127.0.0.1:{fake}/go3/v1/usage
    auth: bearer
    accounts:
      - name: Go-C
        api_key: good-key-c
        max_concurrency: 2
  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    usage_url: http://127.0.0.1:{fake}/go/v1/usage
    auth: bearer
    accounts:
      - name: Go-D
        api_key: good-key-d
        max_concurrency: 2
"#
    );
    let routes = r#"  m-q:
    - {provider: go3, upstream_model: upstream-ok, priority: 1}
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-q")
        .replace("strategy: progress", "strategy: quota");
    let proxy = spawn_proxy(&cfg).await;
    // go3 最差窗口剩余 20%，go 最差窗口剩余 60% → quota 策略选剩余更多的 go（Go-D）
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-q","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-D");
    assert!(resp.headers()["x-tierbend-reason"].to_str().unwrap().contains("strategy=quota"));

    // DeepSeek 余额适配：显式 usage_url 指向 mock 余额接口，按响应形态识别余额窗口
    let bal_providers = format!(
        r#"  - name: dsbal
    wire: chat
    base_url: http://127.0.0.1:{fake}/ds/v1
    usage_url: http://127.0.0.1:{fake}/balance
    auth: bearer
    accounts:
      - name: DS-B
        api_key: good-key-b
        max_concurrency: 2
"#
    );
    let cfg = base_cfg(&bal_providers, "  m-bal:\n    - {provider: dsbal, upstream_model: upstream-chat, priority: 1}\n", "", "m-bal");
    let proxy2 = spawn_proxy(&cfg).await;
    let quota: Value = http().get(url(&proxy2, "/api/quota")).send().await.unwrap().json().await.unwrap();
    let a = &quota["accounts"][0];
    assert_eq!(a["source"], "live", "{a}");
    let w = &a["windows"][0];
    assert_eq!(w["display"], "balance");
    assert_eq!(w["label"], "账户余额");
    assert_eq!(w["symbol"], "¥");
    assert_eq!(w["status"], "ok");
    assert!((w["balance"].as_f64().unwrap() - 12.34).abs() < 1e-9);
}

#[tokio::test]
async fn p1_key_rotation_auto_reenables_401_disabled_account() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: expired-key
        max_concurrency: 2
"#
    );
    let routes = r#"  m-key:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-key");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-key","input":"hi"})).await;
    assert_ne!(resp.status(), 200);

    let snaps: Value = http().get(url(&proxy, "/api/overview")).send().await.unwrap().json().await.unwrap();
    let acc = snaps["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "Go-1").unwrap();
    assert_eq!(acc["state"], "disabled", "{acc}");
    assert!(acc["disabled_reason"].as_str().unwrap().contains("401"), "{acc}");

    // 面板更换 Key 并保存 → 自动恢复
    let edit = json!({
        "accounts": [{"name": "Go-1", "api_key": "good-key", "max_concurrency": 2}],
    });
    let resp = http().put(url(&proxy, "/api/providers/go")).json(&edit).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-key","input":"hi"})).await;
    assert_eq!(resp.status(), 200, "rotated key should auto-recover");
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");
}

#[tokio::test]
async fn p1_pricing_api_updates_cost_and_validates() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    let pricing = json!({
        "currency": "CNY",
        "currency_symbol": "¥",
        "unit": "元",
        "default": {"input_per_million": 2.0, "output_per_million": 4.0, "cache_read_per_million": 0.0, "cache_create_per_million": 0.0},
        "models": {"m-resp": {"input_per_million": 1000000.0, "output_per_million": 0.0, "cache_read_per_million": 0.0, "cache_create_per_million": 0.0}}
    });
    let resp = http().put(url(&proxy, "/api/pricing")).json(&pricing).send().await.unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cfg_now: Value = http().get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    assert_eq!(cfg_now["pricing_currency"], "CNY");
    assert_eq!(cfg_now["pricing_currency_symbol"], "¥");
    assert!(cfg_now.get("pricing_models").is_some());

    // m-resp：input 1000（cache 200），output 500 → 新增输入 800 × 1e6/M = 800
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-resp","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    let logs: Value = http().get(url(&proxy, "/api/requests?limit=1")).send().await.unwrap().json().await.unwrap();
    let cost = logs["requests"][0]["cost"].as_f64().unwrap();
    assert!((cost - 800.0).abs() < 1e-6, "cost={cost}");

    // 非法负单价 → 400，配置不变
    let bad = json!({"default": {"input_per_million": -1.0}});
    let resp = http().put(url(&proxy, "/api/pricing")).json(&bad).send().await.unwrap();
    assert_eq!(resp.status(), 400);
    let cfg_after: Value = http().get(url(&proxy, "/api/config")).send().await.unwrap().json().await.unwrap();
    assert_eq!(cfg_after["pricing_default"]["input_per_million"], 2.0);
    assert!(proxy.cfg_path.with_file_name("config.yaml.bak").is_file());
}


#[tokio::test]
async fn tiered_scheduler_uses_percent_per_day_and_weekly_fallback() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: tier-month
    wire: responses
    base_url: http://127.0.0.1:{fake}/tier/v1
    usage_url: http://127.0.0.1:{fake}/tier/usage
    auth: bearer
    accounts:
      - name: Go-A
        api_key: good-key-a
        max_concurrency: 2
      - name: Go-B
        api_key: good-key-b
        max_concurrency: 2
  - name: tier-week
    wire: responses
    base_url: http://127.0.0.1:{fake}/tier/v1
    usage_url: http://127.0.0.1:{fake}/tier/usage
    auth: bearer
    accounts:
      - name: Go-M
        api_key: good-key-m
        max_concurrency: 2
      - name: Go-W
        api_key: good-key-w
        max_concurrency: 2
"#
    );
    let routes = r#"  m-month:
    - {provider: tier-month, upstream_model: upstream-ok, priority: 1}
  m-week:
    - {provider: tier-week, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-month")
        .replace("strategy: progress", "strategy: tiered");
    let proxy = spawn_proxy(&cfg).await;

    // 月度层：A 剩余 50%/5d=10%/天，B 剩余 70%/10d=7%/天 → 选 A（旧 quota 会选 B）
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-month","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-A");
    let reason = resp.headers()["x-tierbend-reason"].to_str().unwrap();
    assert!(reason.contains("strategy=tiered"), "{reason}");
    assert!(reason.contains("tier=M"), "{reason}");
    assert!(reason.contains("score="), "{reason}");

    // 周度层：Go-M 月窗口耗尽排除，Go-W 无月窗口但有周窗口 → 自动落到 W 层
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-week","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-W");
    let reason = resp.headers()["x-tierbend-reason"].to_str().unwrap();
    assert!(reason.contains("strategy=tiered"), "{reason}");
    assert!(reason.contains("tier=W"), "{reason}");
}

#[tokio::test]
async fn tiered_scheduler_prefers_less_over_progress_over_fresh_account() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: tier-prog
    wire: responses
    base_url: http://127.0.0.1:{fake}/tier/v1
    usage_url: http://127.0.0.1:{fake}/tier/usage
    auth: bearer
    accounts:
      - name: Go-New
        api_key: good-key-new
        max_concurrency: 2
      - name: Go-Ahead
        api_key: good-key-ahead
        max_concurrency: 2
"#
    );
    let routes = "  m-prog:
    - {provider: tier-prog, upstream_model: upstream-ok, priority: 1}
";
    let cfg = base_cfg(&providers, routes, "", "m-prog")
        .replace("strategy: progress", "strategy: tiered");
    let proxy = spawn_proxy(&cfg).await;
    // 新账号剩余更多、天数更多（旧算法按 剩余%/天 会选 Go-New），
    // 但按「超出时间进度越小 / 剩余相对时间越大」应选 Go-Ahead（超出进度 +12% < +29%）。
    let resp = post_json(&proxy, "/v1/responses", json!({"model":"m-prog","input":"hi"})).await;
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-Ahead");
    let reason = resp.headers()["x-tierbend-reason"].to_str().unwrap();
    assert!(reason.contains("strategy=tiered"), "{reason}");
    assert!(reason.contains("score="), "{reason}");
}

#[tokio::test]
async fn quota_live_cache_throttles_and_manual_refresh_forces_probe() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = Arc::clone(&hits);
    let app = Router::new().route(
        "/v1/usage",
        get(move || {
            let hits = Arc::clone(&h);
            async move {
                let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
                let now = chrono::Utc::now().timestamp();
                Json(json!({
                    "usage": {
                        "rolling": {"percent": 20, "status": "ok", "resetsAt": now + 3 * 3600},
                        "weekly": {"percent": 20, "status": "ok", "resetsAt": now + 5 * 86400},
                        "monthly": {"percent": 20 + hit * 10, "status": "ok", "resetsAt": now + 10 * 86400}
                    }
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let providers = format!(
        r#"  - name: cache-go
    wire: responses
    base_url: http://127.0.0.1:{port}/v1
    usage_url: http://127.0.0.1:{port}/v1/usage
    auth: bearer
    accounts:
      - name: Cache-1
        api_key: good-key
        max_concurrency: 2
"#
    );
    let yaml = format!(
        "{}\nquota_live:\n  base_ttl_seconds: 300\n  urgent_ttl_seconds: 300\n  min_probe_interval_seconds: 0\n  probes_per_minute: 50\n",
        base_cfg(&providers, "  m-cache:\n    - {provider: cache-go, upstream_model: upstream-ok, priority: 1}\n", "", "m-cache")
    );
    let proxy = spawn_proxy(&yaml).await;

    let q1: Value = http().get(url(&proxy, "/api/quota")).send().await.unwrap().json().await.unwrap();
    assert_eq!(q1["accounts"][0]["source"], "live");
    assert_eq!(q1["accounts"][0]["windows"].as_array().unwrap().len(), 3);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 5 分钟内再次打开页面：命中缓存，不额外请求上游
    let q2: Value = http().get(url(&proxy, "/api/quota")).send().await.unwrap().json().await.unwrap();
    assert_eq!(q2["accounts"][0]["source"], "live");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "cached snapshot must not trigger another probe");

    // 手动刷新 ?refresh=1：强制探测一次
    let q3: Value = http()
        .get(url(&proxy, "/api/quota?refresh=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(q3["accounts"][0]["source"], "live");
    assert_eq!(hits.load(Ordering::SeqCst), 2, "manual refresh must force one probe");

    // 额度历史时间序列：按所选窗口/时间轴返回每个时间桶池均已用百分比与各 API 贡献占比
    let hist: Value = http()
        .get(url(&proxy, "/api/quota/history?window=monthly&axis=month"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hist["window"], "monthly");
    assert_eq!(hist["axis"], "month");
    // 时间轴按最早样本桶靠左对齐：只有当前桶附近有样本时不再输出前 29 个空桶
    let hist_points = hist["points"].as_array().unwrap();
    assert!(hist_points.len() < 30, "earliest sample anchors the timeline: {}", hist_points.len());
    assert_eq!(hist["start_ts"].as_i64().unwrap() % 86_400, 0);
    assert_eq!(hist_points[0]["ts"].as_i64().unwrap(), hist["start_ts"].as_i64().unwrap());
    assert_eq!(
        hist_points[hist_points.len() - 1]["ts"].as_i64().unwrap() + 86_400,
        hist["end_ts"].as_i64().unwrap()
    );
    let base = hist["baseline_per_hour"].as_f64().unwrap();
    assert!((base - 100.0 / (30.0 * 24.0)).abs() < 1e-9);
    assert_eq!(hist["bucket_seconds"], 86_400);
    let active: Vec<&Value> = hist_points
        .iter()
        .filter(|p| p["total"].as_f64().unwrap_or(0.0) > 0.0)
        .collect();
    assert_eq!(active.len(), 1, "only the current bucket has consumption delta");
    // 两次探测 monthly 30% -> 40%，桶内实际消耗差值为 10%
    assert!((active[0]["total"].as_f64().unwrap() - 10.0).abs() < 1e-6);
    assert_eq!(active[0]["accounts"][0]["name"], "Cache-1");
    assert!((active[0]["accounts"][0]["consumed"].as_f64().unwrap() - 10.0).abs() < 1e-6);

    // 资源池进度：实际用量 / 标准用量（理论日均 × 使用时间）；月度按 reset_at 自然月周期修正
    let progress = hist["progress"].as_array().unwrap();
    assert_eq!(progress.len(), 1);
    let actual = progress[0]["actual"].as_f64().unwrap();
    let standard = progress[0]["standard"].as_f64().unwrap();
    assert!((actual - 40.0).abs() < 1e-6, "actual={actual}");
    assert!(standard > 60.0 && standard < 72.0, "standard={standard}");
    let ratio = progress[0]["progress"].as_f64().unwrap();
    assert!((ratio - actual / standard * 100.0).abs() < 1e-4, "ratio={ratio}");

    // 耗尽预测：最近 1 小时内 30%→40% 的近期日均速度决定耗尽时间，不再用周期初始日均
    let forecast = &hist["forecast"];
    assert!(forecast["avg_daily_usage"].as_f64().unwrap() > 0.0, "forecast={forecast}");
    assert!(forecast["days_left"].as_f64().unwrap() > 0.0, "forecast={forecast}");
    assert!(forecast["depletion_at"].as_i64().unwrap() > hist["generated_at"].as_i64().unwrap());
    assert!(forecast["earliest_reset_at"].as_i64().unwrap() > hist["generated_at"].as_i64().unwrap());

    // 进度参考图：纵轴进度（已用 ÷ 时间进度），近期速度外推且单账号封顶 100%
    let pc = &hist["progress_chart"];
    assert!(pc["progress_pct"].as_f64().unwrap() > 0.0 && pc["progress_pct"].as_f64().unwrap() < 100.0, "{pc}");
    assert!(pc["time_progress_pct"].as_f64().unwrap() > 60.0, "{pc}");
    assert!(pc["used_pct"].as_f64().unwrap() > 39.5, "{pc}");
    let hist_arr = pc["history"].as_array().unwrap();
    assert!(hist_arr.last().unwrap()["progress_pct"].as_f64().is_some(), "{pc}");
    let fc_arr = pc["forecast"].as_array().unwrap();
    assert!(fc_arr.last().unwrap()["progress_pct"].as_f64().is_some(), "{pc}");
    assert!(fc_arr.last().unwrap()["used_pct"].as_f64().unwrap() <= 100.0, "{pc}");

    let bad = http()
        .get(url(&proxy, "/api/quota/history?window=monthly&axis=bad"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
}

#[tokio::test]
async fn quota_history_left_aligns_earliest_bucket_and_computes_progress_ratio() {
    let providers = r#"  - name: hist-go
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - name: Calc-1
        api_key: good-key
        max_concurrency: 2
"#;
    let yaml = base_cfg(
        providers,
        "  m-hist:\n    - {provider: hist-go, upstream_model: upstream-ok, priority: 1}\n",
        "",
        "m-hist",
    );
    let proxy = spawn_proxy(&yaml).await;
    let db = proxy._tmp.path().join("test.db");
    let store = Store::open(&db).unwrap();
    let now = chrono::Utc::now().timestamp();
    let today = now / 86_400 * 86_400;
    let day1 = today - 2 * 86_400 + 3600;
    let day2 = day1 + 86_400;
    let period = 30 * 86_400;
    // 第 1 天：周期已过 3 天（标准 10%），实际已用 15% → 进度 150%
    store.add_live_quota_sample("Calc-1", "monthly", 15.0, Some(day1 + period - 3 * 86_400), period, day1);
    // 第 2 天：同一周期已过 4 天（标准 13.333%），实际已用 20% → 进度 150%
    store.add_live_quota_sample("Calc-1", "monthly", 20.0, Some(day1 + period - 3 * 86_400), period, day2);

    let hist: Value = http()
        .get(url(&proxy, "/api/quota/history?window=monthly&axis=month"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let start_ts = hist["start_ts"].as_i64().unwrap();
    let last_end = hist["end_ts"].as_i64().unwrap();
    assert_eq!(start_ts, today - 2 * 86_400, "earliest sample bucket is the first slot");
    let points = hist["points"].as_array().unwrap();
    assert_eq!(points.len(), 3, "three day buckets from earliest sample to today");
    assert_eq!(points[0]["ts"].as_i64().unwrap(), start_ts);
    // 首个样本只作为基准（无差值），第二个样本给出桶内差值 20-15=5
    assert_eq!(points[0]["total"].as_f64().unwrap(), 0.0);
    assert_eq!(points[1]["total"].as_f64().unwrap(), 5.0);
    assert_eq!(points[2]["ts"].as_i64().unwrap() + 86_400, last_end);

    let progress = hist["progress"].as_array().unwrap();
    assert_eq!(progress.len(), 2);
    assert_eq!(progress[0]["ts"].as_i64().unwrap(), start_ts);
    assert!((progress[0]["actual"].as_f64().unwrap() - 15.0).abs() < 1e-6);
    assert!((progress[0]["standard"].as_f64().unwrap() - 10.0).abs() < 1e-6);
    assert!((progress[0]["progress"].as_f64().unwrap() - 150.0).abs() < 1e-6);
    assert_eq!(progress[1]["ts"].as_i64().unwrap(), start_ts + 86_400);
    assert!((progress[1]["actual"].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert!((progress[1]["standard"].as_f64().unwrap() - 4.0 / 30.0 * 100.0).abs() < 1e-6);
    assert!((progress[1]["progress"].as_f64().unwrap() - 150.0).abs() < 1e-6);

    // 最新桶：已过 4 天，实际 20% → 平均每日 5%；剩余 80% → 16 天后耗尽；最早重置为当前周期 reset_at
    let forecast = &hist["forecast"];
    assert!((forecast["avg_daily_usage"].as_f64().unwrap() - 5.0).abs() < 1e-6, "{forecast}");
    assert!((forecast["days_left"].as_f64().unwrap() - 16.0).abs() < 1e-6, "{forecast}");
    let expected_reset = day1 + period - 3 * 86_400;
    assert_eq!(forecast["earliest_reset_at"].as_i64().unwrap(), expected_reset, "{forecast}");
    assert_eq!(
        forecast["depletion_at"].as_i64().unwrap(),
        now + 16 * 86_400,
        "{forecast}"
    );

    // 进度参考图数据：历史池均已用曲线 + 线性预测 + 逐账号明细
    let pc = &hist["progress_chart"];
    let hist_pts = pc["history"].as_array().unwrap();
    assert!(hist_pts.len() >= 2, "{pc}");
    assert_eq!(hist_pts.last().unwrap()["ts"].as_i64().unwrap(), now);
    assert!((pc["used_pct"].as_f64().unwrap() - 20.0).abs() < 1e-6, "{pc}");
    // 两次样本跨 24 小时 15%→20%：近期日均 5%/天；剩余 80% → 16 天满额，预测在续费日封顶 100%
    assert!((pc["daily_pct"].as_f64().unwrap() - 5.0).abs() < 0.1, "{pc}");
    assert!((pc["days_left"].as_f64().unwrap() - 16.0).abs() < 0.1, "{pc}");
    assert!(pc["progress_pct"].as_f64().is_some(), "{pc}");
    assert!(pc["time_progress_pct"].as_f64().is_some(), "{pc}");
    let fc = pc["forecast"].as_array().unwrap();
    assert!(fc.len() >= 2, "{pc}");
    assert_eq!(fc.last().unwrap()["ts"].as_i64().unwrap(), expected_reset);
    let accs = pc["accounts"].as_array().unwrap();
    assert_eq!(accs.len(), 1);
    assert_eq!(accs[0]["name"], "Calc-1");
    assert!((accs[0]["projected_at_reset_pct"].as_f64().unwrap() - 100.0).abs() < 0.2, "{pc}");
    assert!(accs[0]["excess_pct"].as_f64().is_some(), "{pc}");
}

#[tokio::test]
async fn concurrency_slot_is_soft_cap_and_overflows_when_all_busy() {
    use std::sync::Mutex as StdMutex;
    use tokio::sync::Barrier;

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(Barrier::new(2));
    let hits = Arc::new(StdMutex::new(0usize));
    let active_h = Arc::clone(&active);
    let peak_h = Arc::clone(&peak);
    let barrier_h = Arc::clone(&barrier);
    let hits_h = Arc::clone(&hits);
    let app = Router::new().route(
        "/v1/responses",
        post(move |Json(body): Json<Value>| {
            let active = Arc::clone(&active_h);
            let peak = Arc::clone(&peak_h);
            let barrier = Arc::clone(&barrier_h);
            let hits = Arc::clone(&hits_h);
            async move {
                *hits.lock().unwrap() += 1;
                let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);
                let _ = tokio::time::timeout(std::time::Duration::from_secs(3), barrier.wait()).await;
                active.fetch_sub(1, Ordering::SeqCst);
                let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("m");
                Json(json!({
                    "id": "resp_soft_cap",
                    "object": "response",
                    "status": "completed",
                    "model": model,
                    "output": [{"type":"message","role":"assistant","content":[{"type":"output_text","text":"soft-cap-ok"}]}],
                    "usage": responses_usage_for(model)
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let providers = format!(
        r#"  - name: cap
    wire: responses
    base_url: http://127.0.0.1:{port}/v1
    auth: bearer
    accounts:
      - name: Cap-1
        api_key: good-key
        max_concurrency: 1
"#
    );
    let cfg = base_cfg(
        &providers,
        "  m-cap:
    - {provider: cap, upstream_model: upstream-ok, priority: 1}
",
        "",
        "m-cap",
    );
    let proxy = spawn_proxy(&cfg).await;
    let client = http();
    let send = |agent: &'static str| {
        let c = client.clone();
        let u = url(&proxy, "/v1/responses");
        async move {
            c.post(u)
                .bearer_auth("test-key")
                .header("x-pool-agent", agent)
                .json(&json!({"model":"m-cap","input":"hi"}))
                .send()
                .await
                .unwrap()
        }
    };
    // 软上限 1，只有 1 个账号；两个请求同时进入，第二个必须在首个仍在途时溢出并发而非排队。
    let (r1, r2) = tokio::join!(send("cap-a"), send("cap-b"));
    let s1 = r1.status();
    let reason1 = r1.headers().get("x-tierbend-reason").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let s2 = r2.status();
    let reason2 = r2.headers().get("x-tierbend-reason").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    assert_eq!(s1, 200, "r1={}", r1.text().await.unwrap());
    assert_eq!(s2, 200, "r2={}", r2.text().await.unwrap());
    assert_eq!(peak.load(Ordering::SeqCst), 2, "并发槽位应是软上限：全满时仍可超发");
    assert_eq!(*hits.lock().unwrap(), 2);
    assert!(
        reason1.contains("soft_cap=overflow") || reason2.contains("soft_cap=overflow"),
        "至少一个请求应在全忙时溢出并发: {reason1:?} {reason2:?}"
    );
    // 槽位空闲后下一次请求正常占用，不应标记 overflow。
    let r3 = send("cap-c").await;
    let s3 = r3.status();
    let reason3 = r3.headers().get("x-tierbend-reason").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    assert_eq!(s3, 200, "r3={}", r3.text().await.unwrap());
    assert!(!reason3.contains("soft_cap=overflow"), "空闲槽位不应溢出: {reason3}");
}

#[tokio::test]
async fn error_classification_distinguishes_rate_limit_quota_and_billing() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: rl
    wire: responses
    base_url: http://127.0.0.1:{fake}/rl/v1
    auth: bearer
    accounts:
      - name: RL-1
        api_key: good-key
        max_concurrency: 2
  - name: bill
    wire: responses
    base_url: http://127.0.0.1:{fake}/bill/v1
    auth: bearer
    accounts:
      - name: BILL-1
        api_key: good-key
        max_concurrency: 2
  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Q-1
        api_key: bad-key
        max_concurrency: 2
"#
    );
    let routes = r#"  m-rl:
    - {provider: rl, upstream_model: upstream-ok, priority: 1}
  m-bill:
    - {provider: bill, upstream_model: upstream-ok, priority: 1}
  m-quota:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#;
    let cfg = base_cfg(&providers, routes, "", "m-rl");
    let proxy = spawn_proxy(&cfg).await;

    for (model, account) in [("m-rl", "RL-1"), ("m-bill", "BILL-1"), ("m-quota", "Q-1")] {
        let resp = post_json(&proxy, "/v1/responses", json!({"model": model, "input": "hi"})).await;
        assert_ne!(resp.status(), 200, "{model}");
        let overview: Value = http()
            .get(url(&proxy, "/api/overview"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let acc = overview["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == account)
            .unwrap_or_else(|| panic!("missing account {account}: {overview}"));
        let reason = acc["cooldown_reason"].as_str().unwrap_or("");
        match model {
            "m-rl" => assert!(reason.contains("瞬时限流"), "{account}: {acc}"),
            "m-bill" => assert!(reason.contains("余额"), "{account}: {acc}"),
            _ => assert!(reason.contains("额度"), "{account}: {acc}"),
        }
    }
}

#[tokio::test]
async fn compressed_request_bodies_zstd_gzip_and_limits() {
    use std::io::Write;
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let payload = json!({"model": "m-resp", "input": "hi"}).to_string();

    let zstd_body = zstd::stream::encode_all(payload.as_bytes(), 3).unwrap();
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "zstd")
        .body(zstd_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello");

    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(payload.as_bytes()).unwrap();
    let gz_body = enc.finish().unwrap();
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "gzip")
        .body(gz_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "zstd")
        .body(vec![0u8, 1, 2, 3, 4])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let text = resp.text().await.unwrap();
    assert!(text.contains("invalid_content_encoding"), "{text}");

    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "lz4")
        .body(vec![1, 2, 3])
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 415);
    let text = resp.text().await.unwrap();
    assert!(text.contains("unsupported_content_encoding"), "{text}");

    let huge = json!({"model": "m-resp", "input": "a".repeat(9 * 1024 * 1024)}).to_string();
    let huge_zstd = zstd::stream::encode_all(huge.as_bytes(), 1).unwrap();
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("content-type", "application/json")
        .header("content-encoding", "zstd")
        .body(huge_zstd)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 413);
}


#[tokio::test]
async fn aggregations_api_scoped_requests_and_agent_injection() {
    let fake = start_fake().await;
    let cfg_yaml = base_cfg(
        &providers_go_ds(fake),
        r#"  m-go:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-ds:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
"#,
        "",
        "m-go",
    );
    let proxy = spawn_proxy(&cfg_yaml).await;
    let client = http();

    let agg: Value = client
        .get(url(&proxy, "/api/aggregations"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = agg["aggregations"].as_array().unwrap();
    assert_eq!(items[0]["id"], "all");
    assert_eq!(items[0]["builtin"], true);
    assert_eq!(items[0]["models"], serde_json::json!(["m-go", "m-ds"]));
    assert_eq!(agg["providers"].as_array().unwrap().len(), 2);

    let resp = client
        .post(url(&proxy, "/api/aggregations"))
        .json(&json!({"name": "cheap", "providers": ["ds"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let created: Value = resp.json().await.unwrap();
    assert_eq!(created["id"], "cheap");

    let scoped_models: Value = client
        .get(url(&proxy, "/agg/cheap/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = scoped_models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["m-ds"]);

    let ok = http()
        .post(url(&proxy, "/agg/cheap/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"model": "m-ds", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let denied = http()
        .post(url(&proxy, "/agg/cheap/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"model": "m-go", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 404);
    let default_ok = post_json(&proxy, "/v1/responses", json!({"model": "m-go", "input": "hi"})).await;
    assert_eq!(default_ok.status(), 200);
    let unknown = http()
        .get(url(&proxy, "/agg/no-such/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);

    let resp = client
        .put(url(&proxy, "/api/aggregations/cheap"))
        .json(&json!({"name": "go-only", "providers": ["go"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let models: Value = client
        .get(url(&proxy, "/agg/cheap/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "m-go");

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("agg-agent.yaml");
    let agent_cfg_yaml = base_cfg(
        &providers_go_ds(fake),
        r#"  m-go:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-ds:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
aggregations:
  cheap:
    name: 便宜模型
    providers: [ds]
"#,
        "",
        "m-go",
    );
    std::fs::write(&cfg_path, agent_cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));

    runtime
        .enable_with_aggregation(&cfg, "claude-code", None, Some("cheap"))
        .unwrap();
    let cc: Value = serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap()).unwrap();
    assert_eq!(cc["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:0/agg/cheap");
    assert_eq!(cc["env"]["ANTHROPIC_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"], "m-ds");
    assert_eq!(cc["env"]["ANTHROPIC_SMALL_FAST_MODEL"], "claude-haiku-5-5[1m]");
    assert!(cc["env"].get("ANTHROPIC_DEFAULT_SONNET_MODEL").is_none(), "{cc}");
    assert!(cc["env"].get("ANTHROPIC_DEFAULT_OPUS_MODEL").is_none(), "{cc}");
    assert!(cc["env"].get("ANTHROPIC_DEFAULT_FABLE_MODEL").is_none(), "{cc}");

    runtime
        .enable_with_aggregation(&cfg, "claude-desktop", None, Some("cheap"))
        .unwrap();
    let desktop_profile = format!(
        "Claude-3p/configLibrary/{}.json",
        tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID
    );
    let desktop: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join(&desktop_profile)).unwrap(),
    )
    .unwrap();
    assert_eq!(desktop["inferenceGatewayBaseUrl"], "http://127.0.0.1:0/agg/cheap");
    let dm = desktop["inferenceModels"].as_array().unwrap();
    assert_eq!(dm.len(), 1);
    assert_eq!(dm[0]["labelOverride"], "m-ds");
    assert_eq!(dm[0]["name"], tierbend::agents::claude_desktop_model_id("m-ds", "claude-haiku-5-5"));

    runtime
        .enable_with_aggregation(&cfg, "antigravity", None, Some("cheap"))
        .unwrap();
    let agy: Value = serde_json::from_str(&std::fs::read_to_string(home.join(".gemini/config/config.json")).unwrap()).unwrap();
    assert_eq!(agy["gateway"]["url"], "http://127.0.0.1:0/agg/cheap");
    assert_eq!(agy["models"]["defaultModelId"], "m-ds");
    assert_eq!(agy["models"]["list"].as_array().unwrap().len(), 1);

    assert!(runtime
        .enable_with_aggregation(&cfg, "claude-code", Some("m-go"), Some("cheap"))
        .is_err());

    let resp = client
        .delete(url(&proxy, "/api/aggregations/cheap"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn claude_desktop_safe_model_id_and_count_tokens() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let safe_id = tierbend::agents::claude_desktop_model_id("m-resp", "claude-haiku-5-5");
    assert!(safe_id.starts_with("claude-haiku-"));

    let resp = http()
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": safe_id,
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["model"], "m-resp");
    assert_eq!(body["content"][0]["text"], "hello");

    let resp = http()
        .post(url(&proxy, "/v1/messages/count_tokens"))
        .bearer_auth("test-key")
        .json(&json!({
            "model": "m-resp",
            "system": "You are helpful.",
            "messages": [{"role": "user", "content": "hello world"}],
            "tools": [{"name": "read", "description": "read a file", "input_schema": {"type": "object"}}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let counted: Value = resp.json().await.unwrap();
    assert!(counted["input_tokens"].as_u64().unwrap() > 0, "{counted}");
}

#[tokio::test]
async fn official_quota_api_returns_codex_and_claude_with_comparison_and_log_models() {
    let _serial = official_base_test_lock().lock().await;
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".claude/.credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"claude-token","expiresAt":4102444800000,"refreshToken":"r","subscriptionType":"max"}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".claude.json"),
        r#"{"oauthAccount":{"accountUuid":"acc-1","planDisplayName":"Claude Max"}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join(".codex/auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"official-access-token","account_id":"acct-123"}}"#,
    )
    .unwrap();
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let cfg_path = tmp.path().join("config.yaml");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(tmp.path().join("local"))
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    let _env = EnvVarsGuard::set(&[
        (
            "TIERBEND_CLAUDE_USAGE_URL",
            format!("http://127.0.0.1:{fake}/claude-usage"),
        ),
        (
            "TIERBEND_CODEX_USAGE_URL",
            format!("http://127.0.0.1:{fake}/codex-usage"),
        ),
        (
            "TIERBEND_CODEX_RESET_CREDITS_URL",
            format!("http://127.0.0.1:{fake}/codex-reset-credits"),
        ),
    ]);
    let now = tierbend::store::now_ts();
    let db_path = proxy._tmp.path().join("test.db");
    let store = Store::open(&db_path).unwrap();
    // 主 Agent 官方模型
    seed_request(&store, &db_path, now - 30, "gpt-6.3-astra", "codex-official", "Codex", "official", false, 100, 50);
    // 子 Agent 聚合模型（Tierbend 模式计入聚合接口用量）
    seed_request(&store, &db_path, now - 60, "m-resp", "go", "Codex", "direct", true, 1000, 500);
    // 主 Agent 直接使用聚合模型（不计入聚合接口用量）
    seed_request(&store, &db_path, now - 55, "m-main", "go", "Codex", "direct", false, 4000, 1000);
    // 子 Agent 使用官方模型（不计入主 Agent 官方原生用量）
    seed_request(&store, &db_path, now - 50, "gpt-sub", "codex-official", "Codex", "official", true, 40, 40);
    seed_request(&store, &db_path, now - 8 * 86_400, "gpt-old", "codex-official", "Codex", "official", false, 10, 5);
    seed_request(&store, &db_path, now - 90, "gpt-6.3-mini", "codex-official", "Codex", "official", false, 20, 10);
    seed_request(&store, &db_path, now - 120, "m-chat", "ds", "Claude Code", "direct", true, 200, 100);

    let payload: Value = http()
        .get(url(&proxy, "/api/official-quota"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = payload["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{payload}");
    let codex = &items[0];
    assert_eq!(codex["tool"], "codex");
    assert_eq!(codex["label"], "ChatGPT");
    assert_eq!(codex["success"], true, "{codex}");
    assert_eq!(codex["plan_name"], "Plus");
    assert_eq!(codex["credits_balance"], 62500.0);
    let cw = codex["windows"].as_array().unwrap();
    assert_eq!(cw.len(), 2, "{codex}");
    assert_eq!(cw[0]["key"], "rolling");
    assert_eq!(cw[0]["percent"], 17.0);
    assert_eq!(cw[1]["key"], "weekly");
    assert_eq!(cw[1]["percent"], 55.0);
    let reset = &codex["reset_credits"]["expires_at"];
    assert_eq!(reset.as_array().unwrap().len(), 1, "{codex}");
    let cc = &codex["comparison"];
    assert_eq!(cc["native_tokens"], 180, "{cc}");
    assert_eq!(cc["native_requests"], 2, "{cc}");
    assert_eq!(cc["pool_tokens"], 1500, "{cc}");
    assert_eq!(cc["saved_tokens"], 1500, "{cc}");

    let claude = &items[1];
    assert_eq!(claude["tool"], "claude");
    assert_eq!(claude["label"], "Claude Code");
    assert_eq!(claude["success"], true, "{claude}");
    assert_eq!(claude["plan_name"], "Claude Max");
    assert_eq!(claude["extra_usage"]["used_credits"], 3.5);
    assert_eq!(claude["extra_usage"]["monthly_limit"], 50.0);
    let clw = claude["windows"].as_array().unwrap();
    let names: Vec<&str> = clw
        .iter()
        .filter_map(|w| w["name"].as_str())
        .collect();
    assert!(names.contains(&"five_hour") && names.contains(&"seven_day_opus"), "{claude}");
    let cl = &claude["comparison"];
    assert_eq!(cl["native_tokens"], 0, "{cl}");
    assert_eq!(cl["pool_tokens"], 300, "{cl}");
    assert_eq!(cl["saved_tokens"], 300, "{cl}");

    // Tierbend 模式按 Agent 分组的 5 小时 / 日 / 周 / 月窗口：按总 token 从低到高排序，
    // 主 Agent 直接走聚合的请求与子 Agent 走官方的请求都不计入。
    let tu = &payload["tierbend_usage"];
    for key in ["5h", "day", "week"] {
        let agents = tu[key]["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 2, "{tu}");
        assert_eq!(agents[0]["app"], "Claude Code", "{tu}");
        assert_eq!(agents[0]["native_tokens"], 0, "{tu}");
        assert_eq!(agents[0]["pool_tokens"], 300, "{tu}");
        assert_eq!(agents[1]["app"], "Codex", "{tu}");
        assert_eq!(agents[1]["native_tokens"], 180, "{tu}");
        assert_eq!(agents[1]["pool_tokens"], 1500, "{tu}");
        assert_eq!(agents[1]["native_requests"], 2, "{tu}");
    }
    let month_agents = tu["month"]["agents"].as_array().unwrap();
    assert_eq!(month_agents.len(), 2, "{tu}");
    assert_eq!(month_agents[0]["app"], "Claude Code", "{tu}");
    assert_eq!(month_agents[1]["app"], "Codex", "{tu}");
    assert_eq!(month_agents[1]["native_tokens"], 195, "{tu}");
    assert_eq!(month_agents[1]["pool_tokens"], 1500, "{tu}");

    // OAuth-only 预设（例如 GitHub Copilot）不进入添加供应商页面。
    let presets: Value = http()
        .get(url(&proxy, "/api/presets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let preset_list = presets["presets"].as_array().unwrap();
    assert!(
        preset_list
            .iter()
            .all(|p| p["quota"]["kind"] != "official_login_only"),
        "presets={presets}"
    );
    assert!(
        preset_list.iter().all(|p| p["name"] != "GitHub Copilot"),
        "presets={presets}"
    );

    // 模型筛选：从最近一周日志补齐，官方模型只在对应 Agent / 供应商下出现。
    let usage_codex: Value = http()
        .get(url(&proxy, "/api/usage?range=7d&app=Codex"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let codex_models: Vec<&str> = usage_codex["filters"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(codex_models.contains(&"m-resp"), "{codex_models:?}");
    assert!(codex_models.contains(&"gpt-6.3-astra"), "{codex_models:?}");
    assert!(codex_models.contains(&"gpt-6.3-mini"), "{codex_models:?}");
    assert!(!codex_models.contains(&"gpt-old"), "older than 7d excluded: {codex_models:?}");
    assert!(!codex_models.contains(&"m-chat"), "other app models excluded: {codex_models:?}");

    let usage_official: Value = http()
        .get(url(
            &proxy,
            "/api/usage?range=7d&app=Codex&provider=codex-official",
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let official_models: Vec<&str> = usage_official["filters"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(official_models.contains(&"gpt-6.3-astra"), "{official_models:?}");
    assert!(!official_models.contains(&"m-resp"), "{official_models:?}");

    let usage_claude: Value = http()
        .get(url(&proxy, "/api/usage?range=7d&app=Claude%20Code"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let claude_models: Vec<&str> = usage_claude["filters"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(claude_models.contains(&"m-chat"), "{claude_models:?}");
    assert!(!claude_models.contains(&"gpt-6.3-astra"), "{claude_models:?}");
}

#[tokio::test]
async fn subagent_header_tags_pool_request_in_request_log() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    // Codex 子 Agent 请求带 x-openai-subagent：应标记 subagent=1。
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("user-agent", "codex_cli_rs/0.177.4")
        .header("x-openai-subagent", "1")
        .json(&json!({"model":"m-resp","input":"subagent hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // 主 Agent 直接走聚合模型：无该头，subagent=0。
    let resp = http()
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("user-agent", "codex_cli_rs/0.177.4")
        .json(&json!({"model":"m-resp","input":"main hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let db_path = proxy._tmp.path().join("test.db");
    let conn = rusqlite::Connection::open(db_path).unwrap();
    let flags: Vec<i64> = conn
        .prepare("SELECT subagent FROM requests WHERE app = 'Codex' ORDER BY id ASC")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(flags, vec![1, 0]);
}

#[tokio::test]
async fn claude_gateway_model_discovery_returns_anthropic_shape() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    let openai: Value = http()
        .get(url(&proxy, "/v1/models"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(openai["object"], "list");
    let openai_ids: Vec<&str> = openai["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(!openai_ids.is_empty());

    let anth: Value = http()
        .get(url(&proxy, "/v1/models?limit=1000"))
        .bearer_auth("test-key")
        .header("anthropic-version", "2023-06-01")
        .header("user-agent", "claude-code/2.1.352")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(anth.get("object").is_none(), "{anth}");
    assert_eq!(anth["has_more"], false);
    let data = anth["data"].as_array().unwrap();
    let anth_ids: Vec<&str> = data.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(anth_ids, openai_ids);
    for m in data {
        assert_eq!(m["type"], "model");
        assert!(m["display_name"].as_str().is_some(), "{m}");
        assert!(m["description"].as_str().is_some(), "{m}");
    }
    assert_eq!(anth["first_id"], data[0]["id"]);
    assert_eq!(anth["last_id"], data[data.len() - 1]["id"]);

    // Codex 的模型目录查询带 client_version，保持 OpenAI 形状
    let codex: Value = http()
        .get(url(&proxy, "/v1/models?limit=1000&client_version=0.177.0"))
        .bearer_auth("test-key")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(codex["object"], "list");
}

#[tokio::test]
async fn claude_count_tokens_estimates_structure_not_raw_json() {
    async fn count(proxy: &Running, payload: Value) -> u64 {
        let resp = http()
            .post(url(proxy, "/v1/messages/count_tokens"))
            .bearer_auth("test-key")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body: Value = resp.json().await.unwrap();
        body["input_tokens"].as_u64().unwrap()
    }
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let ascii = count(
        &proxy,
        json!({
            "model": "m-resp",
            "messages": [{"role": "user", "content": "hello"}]
        }),
    )
    .await;
    let cjk = count(
        &proxy,
        json!({
            "model": "m-resp",
            "messages": [{"role": "user", "content": "你好世界"}]
        }),
    )
    .await;
    assert!(cjk > ascii, "ascii={ascii} cjk={cjk}");

    let small_image = count(
        &proxy,
        json!({
            "model": "m-resp",
            "messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
            ]}]
        }),
    )
    .await;
    let huge_data = "A".repeat(200_000);
    let huge_image = count(
        &proxy,
        json!({
            "model": "m-resp",
            "messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": huge_data}}
            ]}]
        }),
    )
    .await;
    assert!(small_image > 1_000, "small={small_image}");
    assert!(
        huge_image <= small_image + 4,
        "base64 length must not inflate token estimate: small={small_image} huge={huge_image}"
    );
}

#[tokio::test]
async fn claude_tool_result_images_forward_as_followup_user_media() {
    let _serial = captured_chat_test_lock().lock().await;
    CAPTURED_CHAT.lock().unwrap().clear();
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let routes = "  m-cap:\n    - {provider: cap, upstream_model: cap-up, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-cap");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(
        &proxy,
        "/v1/messages?beta=true",
        json!({
            "model": "claude-haiku-5-5[1m]",
            "max_tokens": 64,
            "stream": false,
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "call_img", "name": "Read", "input": {"path": "a.png"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_img", "content": [
                        {"type": "text", "text": "caption"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
                    ]},
                    {"type": "text", "text": "continue"}
                ]}
            ]
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let captured = CAPTURED_CHAT.lock().unwrap().clone();
    let sent = captured.last().expect("chat request captured");
    let messages = sent["messages"].as_array().unwrap();
    let tool = messages
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_img")
        .unwrap();
    let tool_content = tool["content"].as_str().unwrap();
    assert!(tool_content.contains("caption"), "{tool_content}");
    assert!(tool_content.contains("tool result media moved"), "{tool_content}");
    assert!(!tool_content.contains("QUJD"), "{tool_content}");
    let media = messages
        .iter()
        .find(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_array()
                    .is_some_and(|parts| parts.iter().any(|p| p["type"] == "image_url"))
        })
        .expect("tool result image must be forwarded in a user message");
    let image = media["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["type"] == "image_url")
        .unwrap();
    assert_eq!(image["image_url"]["url"], "data:image/png;base64,QUJD");
}


#[tokio::test]
async fn agent_config_api_haiku_context_and_codex_catalog() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = format!(
        "{}aggregations:\n  cheap:\n    name: 便宜模型\n    providers: [ds]\n",
        base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp")
    );
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(std::fs::read_to_string(&cfg_path).unwrap().as_str(), runtime).await;
    let admin = http();

    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // 已接入 Agent 置顶；未接入时按固定顺序，动态 Claude 官方模型名随接口返回。
    let initial_ids: Vec<&str> = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(initial_ids[0], "claude-code");
    assert_eq!(initial_ids[1], "claude-desktop");
    assert_eq!(
        listed["claude_official_models"]["sonnet"]["code"],
        "claude-sonnet-5-5[1m]"
    );
    assert_eq!(
        listed["claude_official_models"]["sonnet"]["desktop"],
        "claude-sonnet-5"
    );
    let cc = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "claude-code").unwrap();
    assert_eq!(
        cc["config_fields"],
        serde_json::json!(["haiku_model", "sonnet_model", "opus_model", "fable_model"])
    );
    assert!(cc["haiku_model"].is_null());
    assert!(cc["sonnet_model"].is_null());
    assert!(cc["opus_model"].is_null());
    assert!(cc["fable_model"].is_null());
    let desktop = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "claude-desktop").unwrap();
    assert_eq!(
        desktop["config_fields"],
        serde_json::json!(["haiku_model", "sonnet_model", "opus_model", "fable_model"])
    );
    let codex = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "codex").unwrap();
    assert_eq!(codex["config_fields"], serde_json::json!(["context_window"]));
    assert_eq!(codex["context_window"], 1_000_000);
    let agy = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "antigravity").unwrap();
    assert_eq!(agy["config_fields"], serde_json::json!(["context_window"]));
    assert_eq!(agy["context_window"], 1_000_000);

    // Claude Code：单独配置 Haiku 模型，默认值随主模型但可覆盖
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-code/config"))
        .json(&json!({"aggregation": "all", "model": "m-resp", "haiku_model": "m-chat"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let bad = admin
        .put(url(&proxy, "/api/agents/claude-code/config"))
        .json(&json!({"aggregation": "all", "model": "m-resp", "haiku_model": "no-such"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-code/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cc_json: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cc_json["env"]["ANTHROPIC_MODEL"], "claude-sonnet-5-5[1m]");
    assert_eq!(cc_json["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc_json["env"]["ANTHROPIC_SMALL_FAST_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc_json["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"], "m-chat");
    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cc2 = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "claude-code").unwrap();
    assert_eq!(cc2["haiku_model"], "m-chat");
    assert_eq!(cc2["enabled"], true);

    // 已接入的 Claude Code 置顶到第一位（其余保持固定顺序）
    let ordered: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ordered_ids: Vec<&str> = ordered["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(ordered_ids[0], "claude-code", "{ordered_ids:?}");
    assert!(ordered_ids.contains(&"codex"));

    // Antigravity：上下文上限可手动指定，输出上限固定 1M
    let resp = admin
        .put(url(&proxy, "/api/agents/antigravity/config"))
        .json(&json!({"aggregation": "all", "model": "m-chat", "context_window": 200000}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let bad = admin
        .put(url(&proxy, "/api/agents/antigravity/config"))
        .json(&json!({"aggregation": "all", "model": "m-chat", "context_window": 512}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let resp = admin
        .post(url(&proxy, "/api/agents/antigravity/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let agy_json: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".gemini/config/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(agy_json["models"]["defaultModelId"], "m-chat");
    let agy_models = agy_json["models"]["list"].as_array().unwrap();
    assert_eq!(agy_models.len(), 2);
    for m in agy_models {
        assert_eq!(m["maxTokens"], 200000, "{m}");
        assert_eq!(m["maxOutputTokens"], 1_000_000, "{m}");
    }

    // Codex：context_window 写入池内模型目录条目；配置为整体代理（openai_base_url + model_catalog_json）
    let resp = admin
        .put(url(&proxy, "/api/agents/codex/config"))
        .json(&json!({"aggregation": "cheap", "model": "m-chat", "context_window": 300000}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/codex/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let codex_toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex_toml.contains("openai_base_url = \"http://127.0.0.1:0/agg/cheap/v1\""), "{codex_toml}");
    assert!(codex_toml.contains("model_catalog_json =") && codex_toml.contains("tierbend-model-catalog.json"), "{codex_toml}");
    assert!(codex_toml.contains("default_subagent_model = \"m-chat\""), "{codex_toml}");
    assert!(!codex_toml.contains("model_provider ="), "{codex_toml}");
    assert!(!codex_toml.contains("model_providers"), "{codex_toml}");
    let catalog: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".codex/tierbend-model-catalog.json")).unwrap(),
    )
    .unwrap();
    let models = catalog["models"].as_array().unwrap();
    assert_eq!(models.len(), 1, "{catalog}");
    assert_eq!(models[0]["slug"], "m-chat");
    assert_eq!(models[0]["context_window"], 300000);
    assert_eq!(models[0]["max_context_window"], 300000);
    assert_eq!(models[0]["multi_agent_version"], "v1");
}

#[tokio::test]
async fn pool_responses_strips_stream_options_and_previous_response_id() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;

    // 模拟 Codex 携带 stream_options / previous_response_id 的完整对话请求；
    // 假上游遇到这两个字段会返回 405，与 OpenCode Go portable routing 报错一致。
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-resp",
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "hi"}]}],
            "stream": false,
            "stream_options": {"include_usage": true},
            "previous_response_id": "resp_prev"
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello");

    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-resp",
            "input": "hi",
            "stream": true,
            "stream_options": {"include_usage": true},
            "previous_response_id": "resp_prev"
        }),
    )
    .await;
    assert_eq!(resp.status(), 200);
    assert!(resp.headers()["content-type"].to_str().unwrap().contains("text/event-stream"));
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("response.completed"), "{sse}");
}

#[tokio::test]
async fn claude_request_to_chat_upstream_maps_reasoning_stop_and_tool_choice() {
    let _serial = captured_chat_test_lock().lock().await;
    CAPTURED_CHAT.lock().unwrap().clear();
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let routes = "  m-cap:\n    - {provider: cap, upstream_model: cap-up, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-cap");
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(
        &proxy,
        "/v1/messages?beta=true",
        json!({
            "model": "claude-haiku-5-5[1m]",
            "max_tokens": 64,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "adaptive", "display": "omitted"},
            "output_config": {"effort": "high"},
            "stop_sequences": ["END"],
            "tools": [{"name": "Bash", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "none"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let captured = CAPTURED_CHAT.lock().unwrap().clone();
    let sent = captured.last().expect("chat request captured");
    assert_eq!(sent["reasoning_effort"], "high", "{sent}");
    assert_eq!(sent["stop"], json!(["END"]), "{sent}");
    assert_eq!(sent["tool_choice"], "none", "{sent}");
}

#[tokio::test]
async fn provider_reasoning_levels_map_to_upstream_native_effort() {
    let _serial = captured_chat_test_lock().lock().await;
    CAPTURED_CHAT.lock().unwrap().clear();
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    supports_reasoning_effort: true
    reasoning_effort_levels: [low, high, max]
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let routes = "  m-cap:
    - {provider: cap, upstream_model: cap-up, priority: 1}
";
    let cfg = base_cfg(&providers, routes, "", "m-cap");
    let proxy = spawn_proxy(&cfg).await;

    // Claude 路由：xhigh 经供应商原生档位钳制到 max，low 保持 low
    let resp = post_json(
        &proxy,
        "/v1/messages",
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "xhigh"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        let sent = captured.last().expect("chat request captured");
        assert_eq!(sent["reasoning_effort"], "max", "{sent}");
    }

    // Responses 入站：medium 上钳到 high，ultra 钳到 max
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-cap",
            "input": "hi",
            "reasoning": {"effort": "medium"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        let sent = captured.last().expect("chat request captured");
        assert_eq!(sent["reasoning_effort"], "high", "{sent}");
    }

    // 不支持思考强度时不发送 reasoning_effort
    let providers_off = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    supports_reasoning_effort: false
    reasoning_effort_levels: [low, high, max]
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let cfg_off = base_cfg(&providers_off, routes, "", "m-cap");
    let proxy_off = spawn_proxy(&cfg_off).await;
    let resp = post_json(
        &proxy_off,
        "/v1/responses",
        json!({
            "model": "m-cap",
            "input": "hi",
            "reasoning": {"effort": "high"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        let sent = captured.last().expect("chat request captured");
        assert!(sent.get("reasoning_effort").is_none(), "{sent}");
    }
}

#[tokio::test]
async fn translated_stream_without_terminal_event_returns_error() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: trunc
    wire: responses
    base_url: http://127.0.0.1:{fake}/trunc/v1
    auth: bearer
    accounts:
      - name: T1
        api_key: good-key-1
        max_concurrency: 2
  - name: truncchat
    wire: chat
    base_url: http://127.0.0.1:{fake}/truncchat/v1
    auth: bearer
    accounts:
      - name: T2
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let routes = "  m-trunc-resp:\n    - {provider: trunc, upstream_model: up-r, priority: 1}\n  m-trunc-chat:\n    - {provider: truncchat, upstream_model: up-c, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-trunc-resp");
    let proxy = spawn_proxy(&cfg).await;

    // Anthropic 翻译链路：上游没有终态事件时必须给客户端 error 事件，不能补成 end_turn。
    for model in ["m-trunc-resp", "m-trunc-chat"] {
        let resp = post_json(
            &proxy,
            "/v1/messages?beta=true",
            json!({
                "model": model,
                "max_tokens": 64,
                "stream": true,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .await;
        assert_eq!(resp.status(), 200);
        let sse = resp.text().await.unwrap();
        assert!(sse.contains("\"type\":\"error\""), "{model}: {sse}");
        assert!(!sse.contains("message_stop"), "{model}: {sse}");
        assert!(!sse.contains("end_turn"), "{model}: {sse}");
    }

    // 原生 Responses 池内透传：缺终态时也追加 error 事件并记为错误日志。
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({"model": "m-trunc-resp", "stream": true, "input": "hi"}),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    assert!(sse.contains("\"type\":\"error\""), "{sse}");
}

#[tokio::test]
async fn pool_responses_strips_codex_openai_only_fields() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: strict
    wire: responses
    base_url: http://127.0.0.1:{fake}/strict/v1
    auth: bearer
    accounts:
      - name: Strict-1
        api_key: good-key-strict
        max_concurrency: 2
"#
    );
    let routes = "  m-resp:\n    - {provider: strict, upstream_model: m-strict, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    CAPTURED_STRICT.lock().unwrap().clear();

    // 模拟官方登录的 Codex 创建子 Agent：按 ChatGPT 登录附带 access_programs，并按内置
    // openai 分支附带 include / configuration_update / 条目级密文等私有字段。假上游像
    // OpenCode Go 一样严格拒绝这些字段；Tierbend 池内应在出站前剥离，但保留 reasoning
    // 条目的 encrypted_content 与普通对话内容。
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-resp",
            "stream": false,
            "access_programs": {"cyber": "standard"},
            "include": ["reasoning.encrypted_content", "output.encrypted_content"],
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"},
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "hi"}],
                    "internal_chat_message_metadata_passthrough": {"turn_id": "t1"}
                },
                {"type": "configuration_update", "reasoning": {"effort": "high"}},
                {
                    "type": "reasoning",
                    "summary": [],
                    "encrypted_content": "gAAAA-reasoning"
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "ok"}],
                    "encrypted_content": "gAAAA-message"
                },
                {
                    "type": "function_call",
                    "call_id": "c1",
                    "name": "spawn_agent",
                    "arguments": "{}",
                    "encrypted_content": "gAAAA-call",
                    "encrypted_function_args": ["message"]
                },
                {"type": "function_call_output", "call_id": "c1", "output": "done"}
            ]
        }),
    )
    .await;
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "strict-ok");

    let captured = CAPTURED_STRICT.lock().unwrap().clone();
    let sent = captured.last().expect("upstream request captured");
    assert!(sent.get("access_programs").is_none(), "{sent}");
    assert!(sent.get("stream_options").is_none(), "{sent}");
    assert_eq!(sent["include"], json!(["reasoning.encrypted_content"]), "{sent}");
    assert_eq!(
        sent["input"],
        json!([
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "hi"}]
            },
            {
                "type": "reasoning",
                "summary": [],
                "encrypted_content": "gAAAA-reasoning"
            },
            {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "ok"}]
            },
            {
                "type": "function_call",
                "call_id": "c1",
                "name": "spawn_agent",
                "arguments": "{}"
            },
            {"type": "function_call_output", "call_id": "c1", "output": "done"}
        ])
    );
}

#[tokio::test]
async fn pool_ws_responses_strips_codex_openai_only_fields() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let mut request = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer test-key".parse().unwrap());
    let (mut ws, upgrade) = connect_async(request).await.unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);
    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-resp",
            "stream": true,
            "access_programs": {"cyber": "standard"},
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "hi"}],
                    "internal_chat_message_metadata_passthrough": {"turn_id": "t1"}
                },
                {"type": "configuration_update", "reasoning": {"effort": "high"}}
            ],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false
        }),
    )
    .await;
    let events = collect_ws_events(&mut ws).await;
    assert!(
        events.iter().any(|e| e["type"] == "response.completed"),
        "events={events:?}"
    );
    let _ = ws.close(None).await;
}

#[tokio::test]
async fn pool_sequential_reasoning_summary_streams_as_done_chunks() {
    let fake = start_fake().await;
    let cfg = base_cfg(
        &providers_go_ds(fake),
        "  m-reasoning:
    - {provider: go, upstream_model: m-reasoning, priority: 1}
",
        "",
        "m-reasoning",
    );
    let proxy = spawn_proxy(&cfg).await;
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-reasoning",
            "input": "hi",
            "stream": true,
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"},
            "reasoning": {"effort": "high", "summary": "detailed"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    let events: Vec<Value> = sse
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .collect();
    let done: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "response.reasoning_summary_text.done")
        .collect();
    assert_eq!(done.len(), 2, "{sse}");
    assert_eq!(done[0]["text"], "Thi");
    assert_eq!(done[1]["text"], "nk");
    assert!(events.iter().any(|e| e["type"] == "response.output_text.delta" && e["delta"] == "hello"));
    assert!(events.iter().any(|e| e["type"] == "response.completed"));
}

#[tokio::test]
async fn pool_remote_compaction_v2_works_on_chat_only_gateway() {
    let fake = start_fake().await;
    CAPTURED_COMPACT.lock().unwrap().clear();
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/compact/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
"#
    );
    let cfg = base_cfg(
        &providers,
        "  m-compact:
    - {provider: go, upstream_model: m-compact, priority: 1}
",
        "",
        "m-compact",
    );
    let proxy = spawn_proxy(&cfg).await;

    // 1) Codex 远程压缩 V2 请求：历史 + compaction_trigger，模拟网关不能翻译该控制项
    let resp = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-compact",
            "instructions": "You are Codex.",
            "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}],
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "long history"}]},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "old answer"}]},
                {"type": "compaction_trigger"}
            ],
            "stream": true,
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"}
        }),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let sse = resp.text().await.unwrap();
    let events: Vec<Value> = sse
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .collect();
    let compact_items: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "response.output_item.done" && e["item"]["type"] == "compaction")
        .map(|e| &e["item"])
        .collect();
    assert_eq!(compact_items.len(), 1, "{sse}");
    assert!(
        !events.iter().any(|e| e["type"] == "response.output_item.done"
            && e["item"]["type"] == "message"),
        "{sse}"
    );
    let completed = events
        .iter()
        .find(|e| e["type"] == "response.completed")
        .expect("completed event");
    assert_eq!(completed["response"]["output"].as_array().unwrap().len(), 1, "{sse}");
    assert_eq!(completed["response"]["output"][0]["type"], "compaction", "{sse}");
    let encrypted = compact_items[0]["encrypted_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        encrypted.contains("SUMMARY: keep working on compaction fix"),
        "{encrypted}"
    );

    {
        let captures = CAPTURED_COMPACT.lock().unwrap();
        let first = &captures[0];
        let items = first["input"].as_array().unwrap();
        assert!(
            items.iter().all(|it| it["type"] != "compaction_trigger"),
            "{first}"
        );
        assert!(first.get("tools").is_none(), "{first}");
        assert!(
            items
                .last()
                .unwrap()
                .to_string()
                .contains("CONTEXT CHECKPOINT COMPACTION"),
            "{first}"
        );
    }
    let logs: Value = http()
        .get(url(&proxy, "/api/requests?limit=2"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(logs["requests"][0]["compact"], true);
    assert_eq!(logs["requests"][0]["input_tokens"], 1200);

    // 2) 后续普通请求回放 compaction 项：上游不能看到 compaction 项，只能看到摘要文本
    let resp2 = post_json(
        &proxy,
        "/v1/responses",
        json!({
            "model": "m-compact",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "before"}]},
                {"type": "compaction", "encrypted_content": encrypted},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "what next?"}]}
            ],
            "stream": true
        }),
    )
    .await;
    assert_eq!(resp2.status(), 200);
    let sse2 = resp2.text().await.unwrap();
    assert!(sse2.contains("after-compact-reply"), "{sse2}");
    let captures = CAPTURED_COMPACT.lock().unwrap();
    let second = &captures[1];
    let second_text = second.to_string();
    assert!(
        second["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|it| it["type"] != "compaction"),
        "{second}"
    );
    assert!(
        second_text.contains("SUMMARY: keep working on compaction fix"),
        "{second}"
    );
    assert!(
        second_text.contains("use the information in this summary"),
        "{second}"
    );
}

#[tokio::test]
async fn pool_remote_compaction_v2_works_over_websocket() {
    let fake = start_fake().await;
    CAPTURED_COMPACT_WS.lock().unwrap().clear();
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/compactws/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
"#
    );
    let cfg = base_cfg(
        &providers,
        "  m-compact:
    - {provider: go, upstream_model: m-compact, priority: 1}
",
        "",
        "m-compact",
    );
    let proxy = spawn_proxy(&cfg).await;

    let mut request = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer test-key".parse().unwrap());
    request
        .headers_mut()
        .insert("user-agent", "codex_cli_rs/0.177.4".parse().unwrap());
    let (mut ws, _) = connect_async(request).await.unwrap();

    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-compact",
            "stream": true,
            "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}],
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "long history"}]},
                {"type": "compaction_trigger"}
            ],
            "store": false,
            "include": []
        }),
    )
    .await;
    let events = collect_ws_events(&mut ws).await;
    let done: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "response.output_item.done" && e["item"]["type"] == "compaction")
        .collect();
    assert_eq!(done.len(), 1, "{events:?}");
    let encrypted = done[0]["item"]["encrypted_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(encrypted.contains("SUMMARY: keep working on compaction fix"));
    let completed = events
        .iter()
        .find(|e| e["type"] == "response.completed")
        .expect("completed missing");
    assert_eq!(completed["response"]["output"][0]["type"], "compaction");
    {
        let caps = CAPTURED_COMPACT_WS.lock().unwrap();
        assert!(!caps[0].to_string().contains("compaction_trigger"), "{}", caps[0]);
        assert!(caps[0].get("tools").is_none(), "{}", caps[0]);
    }

    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-compact",
            "stream": true,
            "input": [
                {"type": "compaction", "encrypted_content": encrypted},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "continue"}]}
            ],
            "store": false,
            "include": []
        }),
    )
    .await;
    let events2 = collect_ws_events(&mut ws).await;
    let text: String = events2
        .iter()
        .filter(|e| e["type"] == "response.output_text.delta")
        .filter_map(|e| e["delta"].as_str())
        .collect();
    assert_eq!(text, "after-compact-reply", "{events2:?}");
    let caps = CAPTURED_COMPACT_WS.lock().unwrap();
    let replay = caps[1].to_string();
    assert!(!replay.contains("tierbend-compaction:v1"), "{replay}");
    assert!(replay.contains("SUMMARY: keep working on compaction fix"), "{replay}");
}

#[tokio::test]
async fn aggregation_account_selection_filters_scheduling() {
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
      - name: Go-2
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let mut cfg = base_cfg(
        &providers,
        r#"  m-resp:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
"#,
        "",
        "m-resp",
    );
    cfg.push_str(
        r#"aggregations:
  only2:
    name: 仅账号2
    providers: [go]
    accounts:
      go: [Go-2]
"#,
    );
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();

    let listed: Value = admin
        .get(url(&proxy, "/api/aggregations"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let only2 = listed["aggregations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "only2")
        .unwrap();
    assert_eq!(only2["accounts"]["go"], serde_json::json!(["Go-2"]));
    assert_eq!(only2["account_count"], 1);
    let go = listed["providers"].as_array().unwrap().iter().find(|p| p["name"] == "go").unwrap();
    assert_eq!(go["accounts"], serde_json::json!(["Go-1", "Go-2"]));

    for i in 0..3 {
        let resp = admin
            .post(url(&proxy, "/agg/only2/v1/responses"))
            .bearer_auth("test-key")
            .json(&json!({
                "model": "m-resp",
                "input": "hi",
                "metadata": {"agent": format!("session-{i}")}
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["x-tierbend-account"], "Go-2");
    }

    // 聚合作用域外的账号不能用请求头强制覆盖
    let resp = admin
        .post(url(&proxy, "/agg/only2/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-account", "Go-1")
        .json(&json!({"model": "m-resp", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert!(body["error"]["message"].as_str().unwrap().contains("聚合"), "{body}");

    // 默认聚合仍可使用 Go-1
    let resp = admin
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .header("x-pool-account", "Go-1")
        .json(&json!({"model": "m-resp", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-tierbend-account"], "Go-1");

    // 不存在的账号会被保存接口拒绝
    let resp = admin
        .post(url(&proxy, "/api/aggregations"))
        .json(&json!({"name": "bad", "providers": ["go"], "accounts": {"go": ["Go-9"]}}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
async fn claude_native_model_slot_mappings_code_and_desktop() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    let admin = http();

    // Claude Code：四个官方原生模型槽位分别映射到不同池内模型
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-code/config"))
        .json(&json!({
            "aggregation": "all",
            "model": "m-resp",
            "haiku_model": "m-chat",
            "sonnet_model": "m-resp",
            "opus_model": "m-chat",
            "fable_model": "m-chat"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-code/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cc: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cc["env"]["ANTHROPIC_MODEL"], "claude-sonnet-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_SMALL_FAST_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"], "m-chat");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_SONNET_MODEL"], "claude-sonnet-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_OPUS_MODEL"], "claude-opus-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_FABLE_MODEL"], "claude-fable-5-2[1m]");

    // Claude Desktop：未显式映射的模型默认 haiku；指定 Sonnet 槽位的模型编码为 claude-sonnet-*
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-desktop/config"))
        .json(&json!({
            "aggregation": "all",
            "model": "m-resp",
            "haiku_model": "m-resp",
            "sonnet_model": "m-chat"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-desktop/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let desktop_profile = format!(
        "Claude-3p/configLibrary/{}.json",
        tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID
    );
    let profile: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join(&desktop_profile)).unwrap(),
    )
    .unwrap();
    let models = profile["inferenceModels"].as_array().unwrap();
    let main = models.iter().find(|m| m["labelOverride"] == "m-resp").unwrap();
    let chat = models.iter().find(|m| m["labelOverride"] == "m-chat").unwrap();
    let main_id = main["name"].as_str().unwrap();
    let chat_id = chat["name"].as_str().unwrap();
    // profile 只发布 Claude Desktop 校验器认可的标准 Anthropic route 名，池内别名放在 labelOverride
    assert_eq!(main_id, "claude-haiku-5-5");
    assert_eq!(chat_id, "claude-sonnet-5");
    assert_eq!(main_id, tierbend::agents::claude_desktop_model_id_for("m-resp", "haiku", "claude-haiku-5-5"));
    assert_eq!(chat_id, tierbend::agents::claude_desktop_model_id_for("m-chat", "sonnet", "claude-sonnet-5-5"));

    // 两个原生家族 ID 均可被 /v1/messages 解析回对应池内模型
    for (id, expect_model) in [(main_id, "m-resp"), (chat_id, "m-chat")] {
        let resp = admin
            .post(url(&proxy, "/v1/messages"))
            .bearer_auth("test-key")
            .header("anthropic-version", "2023-06-01")
            .json(&json!({
                "model": id,
                "max_tokens": 64,
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "id={id}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["model"], expect_model, "id={id} body={body}");
    }
    // 带日期 / [1m] / anthropic 前缀的官方角色名同样按槽位解析；未映射槽位回落聚合默认模型
    for (id, expect_model) in [
        ("claude-haiku-4-5-20251001", "m-resp"),
        ("anthropic/claude-sonnet-5-5", "m-chat"),
        ("claude-sonnet-5-5[1m]", "m-chat"),
        ("claude-opus-5", "m-resp"),
    ] {
        let resp = admin
            .post(url(&proxy, "/v1/messages"))
            .bearer_auth("test-key")
            .json(&json!({"model": id, "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "id={id}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["model"], expect_model, "id={id} body={body}");
    }
    // 兼容旧版 claude-fable-* 安全 ID（未映射按 fable → opus → 默认模型回落）
    let legacy_id = tierbend::agents::claude_desktop_model_id_for("m-resp", "fable", "claude-fable-5-2");
    let resp = admin
        .post(url(&proxy, "/v1/messages"))
        .bearer_auth("test-key")
        .json(&json!({"model": legacy_id, "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // Claude Code 请求带 claude-cli UA 时按 Claude Code 自己的槽位解析，不串用 Desktop 配置
    for (id, expect_model) in [
        ("claude-haiku-5-5[1m]", "m-chat"),
        ("claude-sonnet-5-5[1m]", "m-resp"),
        ("claude-opus-5-5[1m]", "m-chat"),
        ("claude-fable-5-2[1m]", "m-chat"),
        ("claude-sonnet-5[1m]", "m-resp"),
        ("claude-opus-5[1m]", "m-chat"),
        ("claude-fable-5[1m]", "m-chat"),
    ] {
        let resp = admin
            .post(url(&proxy, "/v1/messages?beta=true"))
            .bearer_auth("test-key")
            .header("user-agent", "claude-cli/2.1.352 (external, sdk-cli)")
            .header("x-app", "cli")
            .json(&json!({"model": id, "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "id={id}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["model"], expect_model, "id={id} body={body}");
    }
}

#[tokio::test]
async fn claude_slots_default_only_haiku_and_official_option() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, &cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    let admin = http();

    // Claude Code 默认：只映射 Haiku / 快速模型槽位，其余槽位不写环境变量（保持官方原生模型）
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-code/enable"))        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cc: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cc["env"]["ANTHROPIC_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_SMALL_FAST_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME"], "m-resp");
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "claude-haiku-5-5[1m]");
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    assert!(cc["env"].get("ANTHROPIC_DEFAULT_SONNET_MODEL").is_none(), "{cc}");
    assert!(cc["env"].get("ANTHROPIC_DEFAULT_OPUS_MODEL").is_none(), "{cc}");
    assert!(cc["env"].get("ANTHROPIC_DEFAULT_FABLE_MODEL").is_none(), "{cc}");
    assert_eq!(cc["modelPicker"]["replaceBuiltInOptions"], true);
    assert_eq!(cc["modelPicker"]["options"].as_array().unwrap().len(), 1);
    assert_eq!(cc["modelPicker"]["options"][0]["model"], "haiku");
    assert_eq!(cc["modelPicker"]["options"][0]["label"], "Haiku · m-resp");

    // 显式选择「官方原生模型（不映射）」-> 写入时移除对应环境变量；选择跟随默认 -> 写入默认模型
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-code/config"))
        .json(&json!({
            "aggregation": "all",
            "model": "m-resp",
            "haiku_model": "__official__",
            "sonnet_model": "__default__",
            "opus_model": "m-chat",
            "fable_model": "__official__"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-code/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cc: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert!(cc["env"].get("ANTHROPIC_DEFAULT_HAIKU_MODEL").is_none(), "{cc}");
    assert!(cc["env"].get("ANTHROPIC_SMALL_FAST_MODEL").is_none(), "{cc}");
    assert_eq!(cc["env"]["ANTHROPIC_MODEL"], "claude-sonnet-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_SONNET_MODEL"], "claude-sonnet-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_OPUS_MODEL"], "claude-opus-5-5[1m]");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_SONNET_MODEL_NAME"], "m-resp");
    assert_eq!(cc["env"]["ANTHROPIC_DEFAULT_OPUS_MODEL_NAME"], "m-chat");
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL"], "claude-sonnet-5-5[1m]");
    assert_eq!(cc["env"]["CLAUDE_CODE_SUBAGENT_MODEL_FORCE"], "1");
    assert!(cc["env"].get("ANTHROPIC_DEFAULT_FABLE_MODEL").is_none(), "{cc}");
    assert_eq!(cc["modelPicker"]["replaceBuiltInOptions"], true);
    let picker = cc["modelPicker"]["options"].as_array().unwrap();
    assert_eq!(picker.len(), 2, "{cc}");
    assert_eq!(picker[0]["model"], "sonnet");
    assert_eq!(picker[0]["label"], "Sonnet · m-resp");
    assert_eq!(picker[1]["model"], "opus");
    assert_eq!(picker[1]["label"], "Opus · m-chat");

    // Claude Desktop 默认：只发布 Haiku 一个映射，且 profile 文件名 / _meta.appliedId 均为 UUID
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-desktop/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let profile_path = format!(
        "Claude-3p/configLibrary/{}.json",
        tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID
    );
    let profile: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join(&profile_path)).unwrap(),
    )
    .unwrap();
    let models = profile["inferenceModels"].as_array().unwrap();
    assert_eq!(models.len(), 1, "{profile}");
    assert_eq!(models[0]["labelOverride"], "m-resp");
    assert_eq!(models[0]["name"], "claude-haiku-5-5");
    assert_eq!(models[0]["name"], tierbend::agents::claude_desktop_model_id("m-resp", "claude-haiku-5-5"));
    let meta: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join("Claude-3p/configLibrary/_meta.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(meta["appliedId"], tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID);
    assert!(meta["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["id"] == tierbend::agents::CLAUDE_DESKTOP_PROFILE_ID && e["name"] == "Tierbend"));

    // 显式映射 Sonnet / Opus、其余不映射：只发布这两个槽位
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-desktop/config"))
        .json(&json!({
            "aggregation": "all",
            "model": "m-resp",
            "haiku_model": "__official__",
            "sonnet_model": "m-chat",
            "opus_model": "__default__",
            "fable_model": "__official__"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-desktop/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let profile: Value = serde_json::from_str(
        &std::fs::read_to_string(localappdata.join(&profile_path)).unwrap(),
    )
    .unwrap();
    let models = profile["inferenceModels"].as_array().unwrap();
    assert_eq!(models.len(), 2, "{profile}");
    assert_eq!(models[0]["name"], "claude-sonnet-5");
    assert_eq!(models[0]["name"], tierbend::agents::claude_desktop_model_id_for("m-chat", "sonnet", "claude-sonnet-5-5"));
    assert_eq!(models[0]["labelOverride"], "m-chat");
    assert_eq!(models[1]["name"], "claude-opus-5");
    assert_eq!(models[1]["name"], tierbend::agents::claude_desktop_model_id_for("m-resp", "opus", "claude-opus-5-5"));
    assert_eq!(models[1]["labelOverride"], "m-resp");

    // 全部槽位都不映射时 Claude Desktop 没有可发布模型，写入预览应明确拒绝
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-desktop/config"))
        .json(&json!({
            "aggregation": "all",
            "model": "m-resp",
            "haiku_model": "__official__",
            "sonnet_model": "__official__",
            "opus_model": "__official__",
            "fable_model": "__official__"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-desktop/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "{}", resp.text().await.unwrap());

    // Claude Code 全部槽位都设为官方原生模型时，不写入子 Agent 模型与 FORCE
    let resp = admin
        .put(url(&proxy, "/api/agents/claude-code/config"))
        .json(&json!({
            "aggregation": "all",
            "model": "m-resp",
            "haiku_model": "__official__",
            "sonnet_model": "__official__",
            "opus_model": "__official__",
            "fable_model": "__official__"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let resp = admin
        .post(url(&proxy, "/api/agents/claude-code/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let cc: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert!(cc["env"].get("CLAUDE_CODE_SUBAGENT_MODEL").is_none(), "{cc}");
    assert!(cc["env"].get("CLAUDE_CODE_SUBAGENT_MODEL_FORCE").is_none(), "{cc}");
}

#[tokio::test]
async fn provider_fetch_models_uses_form_or_saved_key_and_filters_non_chat() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();
    let base_url = format!("http://127.0.0.1:{fake}/go/v1");

    // 未填写 Key（新增供应商场景）→ 400 提示
    let resp = admin
        .post(url(&proxy, "/api/providers/fetch-models"))
        .json(&json!({"base_url": base_url, "auth": "bearer"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body = resp.text().await.unwrap();
    assert!(body.contains("API Key"), "{body}");

    // Key 错误：上游错误体里的密钥必须脱敏，不回显给前端
    let resp = admin
        .post(url(&proxy, "/api/providers/fetch-models"))
        .json(&json!({"base_url": base_url, "auth": "bearer", "api_key": "bad-secret-key"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body = resp.text().await.unwrap();
    assert!(!body.contains("bad-secret-key"), "{body}");
    assert!(body.contains("***"), "{body}");

    // 正确 Key：解析 data[]，过滤图片/向量等非对话模型
    let resp = admin
        .post(url(&proxy, "/api/providers/fetch-models"))
        .json(&json!({"base_url": base_url, "auth": "bearer", "api_key": "good-key-1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    let ids: Vec<&str> = body["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["model-a", "model-b"]);
    assert_eq!(body["count"], 2);

    // 编辑已有供应商且表单未填新 Key：回退使用已保存账号密钥
    let resp = admin
        .post(url(&proxy, "/api/providers/fetch-models"))
        .json(&json!({"provider": "go", "account": "Go-1", "base_url": base_url, "auth": "bearer", "api_key": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["count"], 2);
}

#[tokio::test]
async fn server_config_api_updates_interface_settings() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();

    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({
            "host": "0.0.0.0",
            "port": 16000,
            "client_key": "new-key-abc",
            "default_model": "m-chat"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["restart_required"], true);

    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("host: 0.0.0.0"), "{saved}");
    assert!(saved.contains("port: 16000"), "{saved}");
    assert!(saved.contains("new-key-abc"), "{saved}");
    assert!(saved.contains("default_model: m-chat"), "{saved}");

    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["server"]["host"], "0.0.0.0");
    assert_eq!(current["server"]["port"], 16000);
    assert_eq!(current["server"]["client_key"], "new-key-abc");
    assert_eq!(current["server"]["default_model"], "m-chat");

    // 新 Key 立即生效；不指定模型时落到新的默认模型 m-chat（DS-1）
    let client = http_no_admin();
    let resp = client
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("test-key")
        .json(&json!({"input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    let resp = client
        .post(url(&proxy, "/v1/responses"))
        .bearer_auth("new-key-abc")
        .json(&json!({"input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    assert_eq!(resp.headers()["x-tierbend-account"], "DS-1");

    // 校验失败不落盘
    for bad in [
        json!({"port": 0}),
        json!({"client_key": ""}),
        json!({"default_model": "no-such-model"}),
        json!({"host": "bad host"}),
    ] {
        let resp = admin
            .put(url(&proxy, "/api/config"))
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "payload={bad}");
    }
}

#[tokio::test]
async fn config_api_updates_pool_quota_hard_floor() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();

    // 只改硬阈值：不触发重启，立即写入 pool.quota 并热重载
    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({
            "quota_hard_floor": 0.01
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["restart_required"], false);

    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("hard_floor: 0.01"), "{saved}");
    assert!(!saved.contains("soft_threshold"), "{saved}");
    assert!(!saved.contains("drain_threshold"), "{saved}");
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["pool"]["quota"]["hard_floor"], 0.01);
    assert!(current["pool"]["quota"].get("soft_threshold").is_none(), "{current}");
    let overview: Value = admin
        .get(url(&proxy, "/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(overview["quota_policy"]["hard_floor"], 0.01);
    assert!(overview["quota_policy"].get("soft_threshold").is_none(), "{overview}");

    // 非法值（越界）→ 400 且配置不变
    for bad in [
        json!({"quota_hard_floor": 2.0}),
        json!({"quota_hard_floor": -0.1}),
    ] {
        let resp = admin
            .put(url(&proxy, "/api/config"))
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400, "payload={bad}");
    }
    let unchanged: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unchanged["pool"]["quota"]["hard_floor"], 0.01);
}

type TestWs = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

async fn send_ws_json(ws: &mut TestWs, value: &Value) {
    let text = serde_json::to_string(value).unwrap();
    ws.send(WsMessage::Text(text.into())).await.unwrap();
}

async fn collect_ws_events(ws: &mut TestWs) -> Vec<Value> {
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

#[tokio::test]
async fn responses_websocket_warmup_incremental_chain_and_full_input() {
    let _serial = captured_chat_test_lock().lock().await;
    CAPTURED_CHAT.lock().unwrap().clear();
    let fake = start_fake().await;
    let providers = format!(
        r#"  - name: cap
    wire: chat
    base_url: http://127.0.0.1:{fake}/cap/v1
    auth: bearer
    accounts:
      - name: Cap-1
        api_key: good-key-cap
        max_concurrency: 2
"#
    );
    let routes = "  m-cap:\n    - {provider: cap, upstream_model: upstream-cap, priority: 1}\n";
    let cfg = base_cfg(&providers, routes, "", "m-cap");
    let proxy = spawn_proxy(&cfg).await;

    // 鉴权失败必须在升级前返回 401。
    let mut bad = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    bad.headers_mut()
        .insert("authorization", "Bearer wrong-key".parse().unwrap());
    assert!(connect_async(bad).await.is_err());

    let mut request = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer test-key".parse().unwrap());
    request
        .headers_mut()
        .insert("user-agent", "codex_cli_rs/0.177.4".parse().unwrap());
    let (mut ws, upgrade) = connect_async(request).await.unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);

    // 1) generate:false 预热帧只回 created/completed，不打上游。
    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-cap",
            "stream": true,
            "generate": false,
            "input": [
                {"role": "developer", "content": [{"type": "input_text", "text": "warmup-dev"}]},
                {"role": "user", "content": [{"type": "input_text", "text": "older question"}]}
            ],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "include": []
        }),
    )
    .await;
    let warm = collect_ws_events(&mut ws).await;
    assert!(warm.iter().any(|e| e["type"] == "response.created"));
    let warm_completed = warm
        .iter()
        .find(|e| e["type"] == "response.completed")
        .expect("warmup completed missing");
    let warm_id = warm_completed["response"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(warm_id.starts_with("resp_ws_warmup_"));
    assert!(
        CAPTURED_CHAT.lock().unwrap().is_empty(),
        "warmup must not call upstream"
    );

    // 2) 第一轮生成：只带增量 input + previous_response_id=预热 id。
    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-cap",
            "stream": true,
            "previous_response_id": warm_id,
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "hello now"}]}],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "include": []
        }),
    )
    .await;
    let first = collect_ws_events(&mut ws).await;
    let text: String = first
        .iter()
        .filter(|e| e["type"] == "response.output_text.delta")
        .filter_map(|e| e["delta"].as_str())
        .collect();
    assert_eq!(text, "hello-chat", "first events: {first:?}");
    let first_completed = first
        .iter()
        .find(|e| e["type"] == "response.completed")
        .expect("first completed missing");
    let first_id = first_completed["response"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        assert_eq!(captured.len(), 1);
        let messages = captured[0]["messages"].to_string();
        for needle in ["warmup-dev", "older question", "hello now"] {
            assert!(
                messages.contains(needle),
                "first upstream missing {needle}: {messages}"
            );
        }
    }

    // 3) 第二轮生成：增量只带新用户消息，链里应补回第一轮 user + assistant 输出。
    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "m-cap",
            "stream": true,
            "previous_response_id": first_id,
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "second question"}]}],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "include": []
        }),
    )
    .await;
    let second = collect_ws_events(&mut ws).await;
    assert!(second.iter().any(|e| e["type"] == "response.completed"));
    {
        let captured = CAPTURED_CHAT.lock().unwrap().clone();
        assert_eq!(captured.len(), 2);
        let messages = captured[1]["messages"].to_string();
        for needle in [
            "warmup-dev",
            "older question",
            "hello now",
            "hello-chat",
            "second question",
        ] {
            assert!(
                messages.contains(needle),
                "second upstream missing {needle}: {messages}"
            );
        }
    }

    // 预热不落请求日志，两轮生成各一条。
    let logs: Value = http()
        .get(url(&proxy, "/api/requests?limit=10"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = logs["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "logs={logs}");
    assert!(rows
        .iter()
        .all(|r| r["route"] == "m-cap" && r["app"] == "Codex"));

    let _ = ws.close(None).await;
}

#[tokio::test]
async fn responses_websocket_official_model_forwards_and_logs_official() {
    let _env_lock = official_base_test_lock().lock().await;
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(
        home.join(".codex/auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"official-access-token","account_id":"acct-123","refresh_token":"r"}}"#,
    )
    .unwrap();
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let path = tmp.path().join("cfg.yaml");
    std::fs::write(&path, &cfg_yaml).unwrap();
    let cfg = config::load(&path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("agents-missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(&cfg_yaml, runtime).await;
    let _base = OfficialBaseEnvGuard::set(&format!("http://127.0.0.1:{fake}/official"));

    let mut request = format!("ws://{}/v1/responses", proxy.addr)
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "user-agent",
        "codex_cli_rs/0.177.4".parse().unwrap(),
    );
    request
        .headers_mut()
        .insert("authorization", "Bearer official-access-token".parse().unwrap());
    let (mut ws, upgrade) = connect_async(request).await.unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);

    send_ws_json(
        &mut ws,
        &json!({
            "type": "response.create",
            "model": "gpt-6.3-astra",
            "stream": true,
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "official over ws"}]}],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "store": false,
            "include": [],
            "stream_options": {"reasoning_summary_delivery": "sequential_cutoff"}
        }),
    )
    .await;
    let mut events = Vec::new();
    for _ in 0..3 {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("timed out waiting for official ws event")
            .unwrap()
            .unwrap();
        let WsMessage::Text(text) = msg else {
            panic!("expected text event");
        };
        events.push(serde_json::from_str::<Value>(text.as_str()).unwrap());
    }
    assert_eq!(events[0]["type"], "response.created");
    assert_eq!(events[0]["official"], true, "event={}", events[0]);
    assert_eq!(events[0]["model"], "gpt-6.3-astra", "event={}", events[0]);
    assert_eq!(events[1]["type"], "response.reasoning_summary_text.done", "events={events:?}");
    assert_eq!(events[1]["text"], "offi", "events={events:?}");
    assert_eq!(events[2]["type"], "response.reasoning_summary_text.done", "events={events:?}");
    assert_eq!(events[2]["text"], "cial", "events={events:?}");

    // 官方请求保留到请求日志（codex-official）；账号/池内额度字段为空或 0。
    let mut official_row = Value::Null;
    for _ in 0..40 {
        let logs: Value = http()
            .get(url(&proxy, "/api/requests?limit=10"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let rows = logs["requests"].as_array().cloned().unwrap_or_default();
        if let Some(row) = rows.iter().find(|r| r["provider"] == "codex-official") {
            official_row = row.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(official_row["provider"], "codex-official");
    assert_eq!(official_row["route"], "gpt-6.3-astra", "row={official_row}");
    assert_eq!(official_row["account"], "", "row={official_row}");
    assert_eq!(official_row["app"], "Codex", "row={official_row}");
    assert_eq!(official_row["path"], "official", "row={official_row}");
    assert_eq!(official_row["status"], 200, "row={official_row}");
    assert_eq!(official_row["weighted_units"].as_f64(), Some(0.0), "row={official_row}");
    // 用量统计的供应商维度也保留官方请求（codex-official），但池内额度权重为 0。
    let usage: Value = http()
        .get(url(&proxy, "/api/usage?range=today"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let providers = usage["breakdown"]["providers"].as_array().cloned().unwrap_or_default();
    assert!(
        providers.iter().any(|r| r["key"] == "codex-official"),
        "usage={usage}"
    );
    assert_eq!(usage["summary"]["requests"], 1, "usage={usage}");
    assert_eq!(usage["summary"]["weighted_units"].as_f64(), Some(0.0), "usage={usage}");
    let _ = ws.close(None).await;
}

#[test]
fn store_migration_backfills_legacy_pool_requests_as_subagent() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("legacy.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        r#"CREATE TABLE requests (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            route TEXT NOT NULL DEFAULT '',
            client_protocol TEXT NOT NULL DEFAULT 'responses',
            aggregation TEXT NOT NULL DEFAULT '',
            agent TEXT NOT NULL DEFAULT '',
            app TEXT NOT NULL DEFAULT '',
            provider TEXT NOT NULL DEFAULT '',
            account TEXT NOT NULL DEFAULT '',
            upstream_model TEXT NOT NULL DEFAULT '',
            affinity_key TEXT NOT NULL DEFAULT '',
            status INTEGER NOT NULL DEFAULT 0,
            upstream_status INTEGER,
            stream INTEGER NOT NULL DEFAULT 0,
            first_token_ms INTEGER,
            duration_ms INTEGER NOT NULL DEFAULT 0,
            input_tokens INTEGER NOT NULL DEFAULT 0,
            output_tokens INTEGER NOT NULL DEFAULT 0,
            cache_read_tokens INTEGER NOT NULL DEFAULT 0,
            cache_create_tokens INTEGER NOT NULL DEFAULT 0,
            reasoning_tokens INTEGER NOT NULL DEFAULT 0,
            usage_estimated INTEGER NOT NULL DEFAULT 0,
            weighted_units REAL NOT NULL DEFAULT 0,
            new_input_tokens INTEGER NOT NULL DEFAULT 0,
            cost REAL NOT NULL DEFAULT 0,
            retries INTEGER NOT NULL DEFAULT 0,
            compact INTEGER NOT NULL DEFAULT 0,
            path TEXT NOT NULL DEFAULT '',
            error TEXT NOT NULL DEFAULT '',
            attempts_json TEXT NOT NULL DEFAULT '',
            decision TEXT NOT NULL DEFAULT ''
        );"#,
    )
    .unwrap();
    conn.execute_batch(
        r#"INSERT INTO requests (ts, route, app, provider, path, input_tokens, output_tokens)
             VALUES (100, 'gpt-6.3-astra', 'Codex', 'codex-official', 'official', 10, 5);
           INSERT INTO requests (ts, route, app, provider, path, input_tokens, output_tokens)
             VALUES (100, 'm-pool', 'Codex', 'go', 'direct', 100, 50);
           INSERT INTO requests (ts, route, app, provider, path, input_tokens, output_tokens)
             VALUES (100, 'm-chat', 'Claude Code', 'ds', 'direct', 200, 100);"#,
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&db).unwrap();
    let codex = store.usage_comparison_since("Codex", 0);
    assert_eq!(codex["native_tokens"], 15, "{codex}");
    assert_eq!(codex["native_requests"], 1, "{codex}");
    assert_eq!(codex["pool_tokens"], 150, "{codex}");
    assert_eq!(codex["pool_requests"], 1, "{codex}");
    // 没有官方原生请求的应用不回填历史池内请求
    let claude = store.usage_comparison_since("Claude Code", 0);
    assert_eq!(claude["pool_tokens"], 0, "{claude}");
    // 按应用分组同样只统计迁移回填后的 Codex，且按总 token 从低到高排序。
    let by_app = store.usage_comparison_by_app_since(0);
    assert_eq!(by_app.len(), 1, "{by_app:?}");
    assert_eq!(by_app[0]["app"], "Codex", "{by_app:?}");
    assert_eq!(by_app[0]["native_tokens"], 15, "{by_app:?}");
    assert_eq!(by_app[0]["pool_tokens"], 150, "{by_app:?}");
}


#[tokio::test]
async fn multi_agent_adapters_register_providers_for_aggregate_gateway() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(
        std::fs::read_to_string(&cfg_path).unwrap().as_str(),
        runtime,
    )
    .await;
    let admin = http();

    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    let new_agents = [
        "grokbuild", "opencode", "openclaw", "hermes", "pi", "mcode", "kimi", "dsh",
        "omp", "copilot", "workbuddy", "codebuddy", "zcode", "qoder",
    ];
    assert_eq!(ids.len(), 18, "{ids:?}");
    for id in new_agents {
        assert!(ids.contains(&id), "missing adapter {id}");
        let resp = admin
            .post(url(&proxy, &format!("/api/agents/{id}/enable")))
            .json(&json!({"confirm": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "enable {id}: {}", resp.text().await.unwrap());
    }

    let read_json = |rel: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(home.join(rel)).unwrap()).unwrap()
    };

    // Grok Build：TOML [models] + [model.*]（Responses）
    let grok = std::fs::read_to_string(home.join(".grok/config.toml")).unwrap();
    assert!(grok.contains("default = \"m-resp\""), "{grok}");
    assert!(grok.contains("base_url = \"http://127.0.0.1:0/v1\""), "{grok}");
    assert!(grok.contains("api_backend = \"responses\""), "{grok}");
    assert!(grok.contains("[model.m-chat]"), "{grok}");

    // OpenCode：provider.tierbend OpenAI-compatible，模型表含两条路由
    let opencode = read_json(".config/opencode/opencode.json");
    assert_eq!(opencode["provider"]["tierbend"]["npm"], "@ai-sdk/openai-compatible");
    assert_eq!(opencode["provider"]["tierbend"]["options"]["baseURL"], "http://127.0.0.1:0/v1");
    assert!(opencode["provider"]["tierbend"]["models"]["m-resp"].is_object());
    assert!(opencode["provider"]["tierbend"]["models"]["m-chat"].is_object());

    // OpenClaw：models.providers.tierbend（OpenAI chat completions）
    let openclaw = read_json(".openclaw/openclaw.json");
    let oc = &openclaw["models"]["providers"]["tierbend"];
    assert_eq!(oc["api"], "openai-completions");
    assert_eq!(oc["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(oc["models"].as_array().unwrap().len(), 2);

    // Hermes：custom_providers 数组
    let hermes: Value = serde_yaml::from_str::<serde_json::Value>(
        &std::fs::read_to_string(home.join(".hermes/config.yaml")).unwrap(),
    )
    .unwrap();
    let hp = hermes["custom_providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "tierbend")
        .unwrap();
    assert_eq!(hp["base_url"], "http://127.0.0.1:0/v1");
    assert_eq!(hp["api_mode"], "chat_completions");
    assert!(hp["models"]["m-resp"].is_object());

    // Pi：models.json providers.tierbend
    let pi = read_json(".pi/agent/models.json");
    assert_eq!(pi["providers"]["tierbend"]["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(pi["providers"]["tierbend"]["api"], "openai-completions");
    assert_eq!(pi["providers"]["tierbend"]["models"].as_array().unwrap().len(), 2);

    // MiniMax Code：custom_provider.tierbend YAML
    let mcode: Value = serde_yaml::from_str::<serde_json::Value>(
        &std::fs::read_to_string(home.join(".minimax/config.yaml")).unwrap(),
    )
    .unwrap();
    let mc = &mcode["custom_provider"]["tierbend"];
    assert_eq!(mc["api"], "openai-completions");
    assert_eq!(mc["options"]["baseURL"], "http://127.0.0.1:0/v1");
    assert!(mc["models"]["m-resp"].is_object());

    // Kimi Code：config.toml [providers.tierbend] + [models.*]
    let kimi = std::fs::read_to_string(home.join(".kimi-code/config.toml")).unwrap();
    assert!(kimi.contains("[providers.tierbend]"), "{kimi}");
    assert!(kimi.contains("type = \"openai\""), "{kimi}");
    assert!(kimi.contains("provider = \"tierbend\""), "{kimi}");
    assert!(kimi.contains("m-resp"), "{kimi}");

    // DeepSeek Harness：web/desktop cordis.patch.yml 的 llm-pi-ai providers.tierbend
    for profile in ["web", "desktop"] {
        let dsh: Value = serde_yaml::from_str::<serde_json::Value>(
            &std::fs::read_to_string(
                home.join(format!(".dsh/profiles/{profile}/cordis.patch.yml")),
            )
            .unwrap(),
        )
        .unwrap();
        let entry = dsh
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "llm-pi-ai")
            .unwrap();
        let dp = &entry["config"]["providers"]["tierbend"];
        assert_eq!(dp["api"], "openai-completions");
        assert_eq!(dp["baseURL"], "http://127.0.0.1:0/v1");
        assert_eq!(dp["models"].as_array().unwrap().len(), 2);
    }

    // Oh My Pi：models.yml providers.tierbend YAML
    let omp: Value = serde_yaml::from_str::<serde_json::Value>(
        &std::fs::read_to_string(home.join(".omp/agent/models.yml")).unwrap(),
    )
    .unwrap();
    assert_eq!(omp["providers"]["tierbend"]["api"], "openai-completions");
    assert_eq!(omp["providers"]["tierbend"]["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(omp["providers"]["tierbend"]["models"].as_array().unwrap().len(), 2);

    // GitHub Copilot CLI：providers.json
    let cop = read_json(".copilot/providers.json");
    let cp = cop["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "tierbend")
        .unwrap();
    assert_eq!(cp["type"], "openai");
    assert_eq!(cp["wireApi"], "completions");
    assert_eq!(cp["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(cop["models"].as_array().unwrap().len(), 2);

    // WorkBuddy：models.json 模型条目（两个版本路径都写）
    for rel in [".workbuddy/models.json", ".workbuddy-ai/models.json"] {
        let wb = read_json(rel);
        let arr = wb["models"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["url"], "http://127.0.0.1:0/v1/chat/completions");
        assert_eq!(arr[0]["ccSwitchProviderId"], "tierbend");
    }

    // CodeBuddy CLI：models.json
    let cb = read_json(".codebuddy/models.json");
    let cbm = cb["models"].as_array().unwrap();
    assert_eq!(cbm.len(), 2);
    assert_eq!(cbm[0]["url"], "http://127.0.0.1:0/v1/chat/completions");
    assert_eq!(cbm[0]["vendor"], "Tierbend");

    // ZCode：provider_config.json providerRules
    let zc = read_json(".zcode/v2/provider_config.json");
    let rules = zc["config"]["providerConfigRules"]["providerRules"]
        .as_array()
        .unwrap();
    let zr = rules
        .iter()
        .find(|r| r["providerId"] == "tierbend")
        .unwrap();
    assert_eq!(zr["config"]["api"]["type"], "openai-chat-completions");
    assert_eq!(zr["config"]["api"]["baseUrl"], "http://127.0.0.1:0/v1");
    assert_eq!(zr["config"]["modelOrder"].as_array().unwrap().len(), 2);

    // Qoder CLI：settings.json providers.tierbend（国内/国际版路径）
    for rel in [".qoder/settings.json", ".qoder-cn/settings.json"] {
        let qd = read_json(rel);
        let qp = &qd["providers"]["tierbend"];
        assert_eq!(qp["protocol"], "openai");
        assert_eq!(qp["baseUrl"], "http://127.0.0.1:0/v1");
        assert_eq!(qp["models"].as_array().unwrap().len(), 2);
    }

    // 停用新增 Agent 恢复/清理快照
    let resp = admin
        .post(url(&proxy, "/api/agents/grokbuild/disable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(!home.join(".grok/config.toml").exists());
    let resp = admin
        .post(url(&proxy, "/api/agents/opencode/disable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(!home.join(".config/opencode/opencode.json").exists());
}

#[tokio::test]
async fn agent_reasoning_levels_injected_per_client_format() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cfg_path = tmp.path().join("config.yaml");
    let providers = format!(
        r#"  - name: go
    wire: responses
    base_url: http://127.0.0.1:{fake}/go/v1
    auth: bearer
    supports_reasoning_effort: true
    reasoning_effort_levels: [low, high, max]
    default_reasoning_effort: max
    accounts:
      - name: Go-1
        api_key: good-key-1
        max_concurrency: 2
  - name: ds
    wire: chat
    base_url: http://127.0.0.1:{fake}/ds/v1
    auth: bearer
    accounts:
      - name: DS-1
        api_key: good-key-2
        max_concurrency: 2
"#
    );
    let routes = r#"  m-resp:
    - {provider: go, upstream_model: upstream-ok, priority: 1}
  m-chat:
    - {provider: ds, upstream_model: upstream-chat, priority: 1}
"#;
    let cfg_yaml = base_cfg(&providers, routes, "", "m-resp");
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(
        std::fs::read_to_string(&cfg_path).unwrap().as_str(),
        runtime,
    )
    .await;
    let admin = http();
    for id in ["zcode", "dsh", "kimi"] {
        let resp = admin
            .post(url(&proxy, &format!("/api/agents/{id}/enable")))
            .json(&json!({"confirm": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "enable {id}: {}", resp.text().await.unwrap());
    }
    let read_json = |rel: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(home.join(rel)).unwrap()).unwrap()
    };

    // ZCode：providerModelRules 写入 reasoningLevel.values 与 Chat 映射，仅对有原生档位的模型
    let zc = read_json(".zcode/v2/provider_config.json");
    let rules = zc["config"]["modelConfigRules"]["providerModelRules"]
        .as_array()
        .unwrap();
    let tier_rules: Vec<&Value> = rules
        .iter()
        .filter(|r| r["providerId"] == "tierbend")
        .collect();
    assert_eq!(tier_rules.len(), 1, "{zc}");
    assert_eq!(tier_rules[0]["modelId"], "m-resp");
    assert_eq!(
        tier_rules[0]["config"]["optionSpecs"]["reasoningLevel"]["values"],
        json!(["low", "high", "max"]),
        "{zc}"
    );
    let map = tier_rules[0]["config"]["optionSpecs"]["reasoningLevel"]["map"]
        .as_str()
        .unwrap();
    assert!(map.contains("reasoning_effort"), "{map}");
    assert!(
        zc["config"]["modelConfigRules"]["manualProviderModelRules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["providerId"] != "tierbend"),
        "{zc}"
    );
    // 重复写入保持幂等，不产生重复规则
    let resp = admin
        .post(url(&proxy, "/api/agents/zcode/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let zc2 = read_json(".zcode/v2/provider_config.json");
    assert_eq!(
        zc2["config"]["modelConfigRules"]["providerModelRules"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["providerId"] == "tierbend")
            .count(),
        1,
        "{zc2}"
    );

    // DeepSeek Harness：llm-pi-ai 模型 reasoningEfforts（off 对应 none）
    let dsh: Value = serde_yaml::from_str::<serde_json::Value>(
        &std::fs::read_to_string(home.join(".dsh/profiles/web/cordis.patch.yml")).unwrap(),
    )
    .unwrap();
    let entry = dsh
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "llm-pi-ai")
        .unwrap();
    let dsh_models = entry["config"]["providers"]["tierbend"]["models"]
        .as_array()
        .unwrap();
    let dsh_resp = dsh_models.iter().find(|m| m["id"] == "m-resp").unwrap();
    assert_eq!(
        dsh_resp["reasoningEfforts"],
        json!({"low": "low", "high": "high", "max": "max"}),
        "{dsh}"
    );
    let dsh_chat = dsh_models.iter().find(|m| m["id"] == "m-chat").unwrap();
    assert!(dsh_chat.get("reasoningEfforts").is_none(), "{dsh}");

    // Kimi Code：support_efforts + default_effort
    let kimi = std::fs::read_to_string(home.join(".kimi-code/config.toml")).unwrap();
    let resp_block = kimi
        .split("[models.m-resp]")
        .nth(1)
        .unwrap()
        .split("
[")
        .next()
        .unwrap();
    assert!(resp_block.contains("support_efforts = ["), "{kimi}");
    assert!(
        resp_block.contains("\"low\"") && resp_block.contains("\"high\"") && resp_block.contains("\"max\""),
        "{kimi}"
    );
    assert!(resp_block.contains("default_effort = \"max\""), "{kimi}");
    let chat_block = kimi
        .split("[models.m-chat]")
        .nth(1)
        .unwrap()
        .split("
[")
        .next()
        .unwrap();
    assert!(!chat_block.contains("support_efforts"), "{kimi}");
}

#[test]
fn tierbend_usage_windows_include_time_series_points() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("series.db");
    let store = Store::open(&db).unwrap();
    let now = 1_800_000_000_i64;
    let hour_end = ((now / 3600) + 1) * 3600;
    let start = hour_end - 5 * 3600;
    // 5 小时窗口第 0 桶：Codex 官方原生 + Claude Code 聚合子 Agent
    seed_request(&store, &db, start + 60, "gpt-6.3-astra", "codex-official", "Codex", "official", false, 100, 50);
    seed_request(&store, &db, start + 120, "m-chat", "ds", "Claude Code", "direct", true, 200, 100);
    // 第 2 桶：Codex 聚合子 Agent
    seed_request(&store, &db, start + 2 * 3600 + 30, "m-resp", "go", "Codex", "direct", true, 400, 200);
    // 6 小时前：在 5 小时窗口外、日窗口内（第 18 桶）
    seed_request(&store, &db, start - 3600, "gpt-old", "codex-official", "Codex", "official", false, 20, 10);
    // 主 Agent 直接走聚合 / 子 Agent 走官方都不计入
    seed_request(&store, &db, start + 90, "m-main", "go", "Codex", "direct", false, 900, 100);
    seed_request(&store, &db, start + 95, "gpt-sub", "codex-official", "Codex", "official", true, 90, 10);

    let tu = tierbend::official_quota::tierbend_usage_windows(&store, now);
    let five = &tu["5h"];
    assert_eq!(five["bucket_seconds"], 3600, "{five}");
    assert_eq!(five["start_ts"], start, "{five}");
    assert_eq!(five["end_ts"], hour_end, "{five}");
    let pts = five["points"].as_array().unwrap();
    assert_eq!(pts.len(), 5, "{five}");
    assert_eq!(pts[0]["native_tokens"], 150, "{five}");
    assert_eq!(pts[0]["pool_tokens"], 300, "{five}");
    assert_eq!(pts[0]["agents"]["Codex"]["native_tokens"], 150, "{five}");
    assert_eq!(pts[0]["agents"]["Claude Code"]["pool_tokens"], 300, "{five}");
    assert_eq!(pts[1]["native_tokens"], 0, "{five}");
    assert_eq!(pts[1]["pool_tokens"], 0, "{five}");
    assert_eq!(pts[2]["native_tokens"], 0, "{five}");
    assert_eq!(pts[2]["pool_tokens"], 600, "{five}");
    assert_eq!(pts[2]["agents"]["Codex"]["pool_tokens"], 600, "{five}");
    assert_eq!(pts[2]["agents"]["Codex"]["pool_requests"], 1, "{five}");
    let agents = five["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 2, "{five}");
    assert_eq!(agents[0]["app"], "Claude Code", "{five}");
    assert_eq!(agents[1]["app"], "Codex", "{five}");
    assert_eq!(agents[1]["native_tokens"], 150, "{five}");
    assert_eq!(agents[1]["pool_tokens"], 600, "{five}");

    let day = &tu["day"];
    assert_eq!(day["bucket_seconds"], 3600, "{day}");
    let day_pts = day["points"].as_array().unwrap();
    assert_eq!(day_pts.len(), 24, "{day}");
    assert_eq!(day_pts[18]["native_tokens"], 30, "{day}");
    assert_eq!(day_pts[18]["agents"]["Codex"]["native_tokens"], 30, "{day}");

    let week = &tu["week"];
    assert_eq!(week["bucket_seconds"], 86_400, "{week}");
    assert_eq!(week["points"].as_array().unwrap().len(), 7, "{week}");
    let month = &tu["month"];
    assert_eq!(month["bucket_seconds"], 86_400, "{month}");
    assert_eq!(month["points"].as_array().unwrap().len(), 30, "{month}");
}

#[tokio::test]
async fn agent_config_path_override_writes_custom_file_and_restores() {
    let fake = start_fake().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let localappdata = tmp.path().join("local");
    let cfg_path = tmp.path().join("config.yaml");
    let cfg_yaml = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    std::fs::write(&cfg_path, cfg_yaml).unwrap();
    let cfg = config::load(&cfg_path).unwrap();
    let runtime = AgentRuntime::new(&cfg)
        .with_home(home.clone())
        .with_adapters_dir(tmp.path().join("missing"))
        .with_localappdata(localappdata.clone())
        .with_appdata(tmp.path().join("roaming"))
        .with_state_path(tmp.path().join("state/agents.json"));
    let proxy = spawn_proxy_with_agents(
        std::fs::read_to_string(&cfg_path).unwrap().as_str(),
        runtime,
    )
    .await;
    let admin = http();
    let default_path = home.join(".copilot").join("providers.json");
    let default_str = default_path.to_string_lossy().to_string();
    let custom_path = home.join("custom").join("copilot-providers.json");
    let custom_str = custom_path.to_string_lossy().to_string();

    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let copilot = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "copilot")
        .unwrap();
    assert_eq!(copilot["default_config_path"], default_str.as_str(), "{copilot}");
    assert!(copilot["config_path"].is_null(), "{copilot}");
    assert_eq!(copilot["files"][0], default_str.as_str(), "{copilot}");

    // 模板路径：{home} 按运行时 home 展开后写入
    let resp = admin
        .put(url(&proxy, "/api/agents/copilot/config"))
        .json(&json!({"aggregation": "all", "config_path": "{home}/custom/copilot-providers.json"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let copilot = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "copilot")
        .unwrap();
    assert_eq!(copilot["config_path"], "{home}/custom/copilot-providers.json");
    assert_eq!(copilot["files"][0], custom_str.as_str(), "{copilot}");

    let resp = admin
        .post(url(&proxy, "/api/agents/copilot/enable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    assert!(custom_path.is_file(), "custom config should be created");
    assert!(!default_path.exists(), "default config should stay untouched");
    let body = std::fs::read_to_string(&custom_path).unwrap();
    assert!(body.contains("tierbend"), "{body}");

    let resp = admin
        .post(url(&proxy, "/api/agents/copilot/disable"))
        .json(&json!({"confirm": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    assert!(!custom_path.exists(), "custom config should be removed on disable");

    // 传空字符串清空覆盖，回到默认路径
    let resp = admin
        .put(url(&proxy, "/api/agents/copilot/config"))
        .json(&json!({"aggregation": "all", "config_path": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let listed: Value = admin
        .get(url(&proxy, "/api/agents"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let copilot = listed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "copilot")
        .unwrap();
    assert!(copilot["config_path"].is_null(), "{copilot}");
    assert_eq!(copilot["files"][0], default_str.as_str(), "{copilot}");

    // 指向目录应拒绝
    let dir = home.join("some-dir");
    std::fs::create_dir_all(&dir).unwrap();
    let resp = admin
        .put(url(&proxy, "/api/agents/copilot/config"))
        .json(&json!({"aggregation": "all", "config_path": dir.to_string_lossy()}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "{}", resp.text().await.unwrap());
}

#[tokio::test]
async fn config_api_updates_ui_language_and_exposes_effective_language() {
    let fake = start_fake().await;
    let cfg = base_cfg(&providers_go_ds(fake), two_routes(), "", "m-resp");
    let proxy = spawn_proxy(&cfg).await;
    let admin = http();

    // 默认 auto：至少暴露设置、生效语言与系统语言，且页面注入语言引导
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["language"], "auto");
    assert_eq!(current["server"]["language"], "auto");
    let effective = current["effective_language"].as_str().unwrap().to_string();
    assert!(effective == "zh" || effective == "en", "{current}");

    let index = admin
        .get(url(&proxy, "/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(index.contains("__TIERBEND_I18N__"), "index should inject language bootstrap");
    assert!(index.contains("\"setting\":\"auto\""), "{index}");

    // 切到英语：立即写入 server.language 并更新生效语言
    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({"language": "en"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", resp.text().await.unwrap());
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["restart_required"], false);
    let saved = std::fs::read_to_string(&proxy.cfg_path).unwrap();
    assert!(saved.contains("language: en"), "{saved}");
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["language"], "en");
    assert_eq!(current["effective_language"], "en");
    let overview: Value = admin
        .get(url(&proxy, "/api/overview"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(overview["effective_language"], "en");

    // 切回中文
    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({"language": "zh"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["effective_language"], "zh");

    // 未知值回落 auto（不报错）
    let resp = admin
        .put(url(&proxy, "/api/config"))
        .json(&json!({"language": "fr"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let current: Value = admin
        .get(url(&proxy, "/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["language"], "auto");

    // 英文词典静态资源可访问且包含核心键
    let dict = admin
        .get(url(&proxy, "/i18n_en.json"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(dict.contains("\"供应商\": \"Providers\""), "{}", &dict[..dict.len().min(200)]);
}
