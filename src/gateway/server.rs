//! Axum HTTP 服务：OpenAI Responses / Anthropic Messages 入站、聚合入口、管理 API 与静态 UI。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Read;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;

use crate::agents::AgentRuntime;
use crate::config::{AuthKind, BelowFloor, Config, Protocol, ProxyPolicy, SyncMode, Wire};
use crate::config_edit;
use crate::network::{self, NetworkManager};
use crate::runtime::{AcquireSpec, ErrorKind, Lease, Pool, TierLevel};
use crate::store::{now_ts, LogFilter, RequestLog, Store};
use crate::translate::{self, ChatStreamTranslator, ResponsesToAnthropicStream, SequentialReasoningStream, UsageTap};
use crate::upstream;
use crate::usage::{raw_cost, uncached_input, weighted_units, TokenUsage};

const INDEX_HTML: &str = include_str!("../../web/index.html");
const APP_CSS: &str = include_str!("../../web/app.css");
const APP_JS: &str = include_str!("../../web/app.js");
const I18N_EN_JSON: &str = include_str!("../../web/i18n_en.json");
const PRESETS_YAML: &str = include_str!("../../assets/config/presets.yaml");

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub store: Arc<Store>,
    pub pool: Arc<Pool>,
    pub network: Arc<NetworkManager>,
    pub admission: Arc<Admission>,
    pub agents: Arc<AgentRuntime>,
    pub started_at: i64,
}

pub type SharedState = Arc<RwLock<AppState>>;

fn snapshot(shared: &SharedState) -> AppState {
    shared.read().unwrap().clone()
}

impl AppState {
    pub fn new(cfg: Arc<Config>) -> anyhow::Result<Self> {
        crate::i18n::apply_config(&cfg.server.language);
        let db_path = crate::config::resolve_db_path(&cfg);
        let store = Arc::new(Store::open(db_path)?);
        let pool = Arc::new(Pool::new(Arc::clone(&cfg), Arc::clone(&store)));
        let network = Arc::new(NetworkManager::new(cfg.network.proxy.clone()));
        network.spawn_initial_probe();
        let admission = Arc::new(Admission::new(
            cfg.server.max_inflight,
            cfg.server.max_inflight_mb.saturating_mul(1024 * 1024),
        ));
        let agents = Arc::new(AgentRuntime::new(&cfg));
        Ok(Self {
            cfg,
            store,
            pool,
            network,
            admission,
            agents,
            started_at: now_ts(),
        })
    }
}

pub struct Admission {
    pub max_inflight: usize,
    pub max_bytes: usize,
    inner: Mutex<AdmissionInner>,
}

struct AdmissionInner {
    inflight: usize,
    bytes: usize,
}

pub struct AdmissionGuard {
    admission: Arc<Admission>,
    bytes: usize,
}

impl Admission {
    pub fn new(max_inflight: usize, max_bytes: usize) -> Self {
        Self {
            max_inflight,
            max_bytes,
            inner: Mutex::new(AdmissionInner {
                inflight: 0,
                bytes: 0,
            }),
        }
    }

    pub fn try_enter(self: &Arc<Self>, nbytes: usize) -> Result<AdmissionGuard, String> {
        let mut inner = self.inner.lock().unwrap();
        if inner.inflight >= self.max_inflight {
            return Err(format!("在途请求已达上限 {}", self.max_inflight));
        }
        if nbytes > 0 && inner.bytes.saturating_add(nbytes) > self.max_bytes {
            return Err(format!(
                "在途请求体总量已达上限 {}MB",
                self.max_bytes / (1024 * 1024)
            ));
        }
        inner.inflight += 1;
        inner.bytes += nbytes;
        Ok(AdmissionGuard {
            admission: Arc::clone(self),
            bytes: nbytes,
        })
    }

    pub fn snapshot(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        json!({
            "inflight": inner.inflight,
            "bytes": inner.bytes,
            "max_inflight": self.max_inflight,
            "max_bytes": self.max_bytes,
        })
    }
}

impl AdmissionGuard {
    pub fn add_bytes(&mut self, additional: usize) -> Result<(), String> {
        if additional == 0 {
            return Ok(());
        }
        let mut inner = self.admission.inner.lock().unwrap();
        if inner.bytes.saturating_add(additional) > self.admission.max_bytes {
            return Err("在途请求体总量超限".into());
        }
        inner.bytes += additional;
        self.bytes += additional;
        Ok(())
    }
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let mut inner = self.admission.inner.lock().unwrap();
        inner.inflight = inner.inflight.saturating_sub(1);
        inner.bytes = inner.bytes.saturating_sub(self.bytes);
    }
}

// ================================================================ 路由

pub fn router(state: SharedState) -> Router {
    crate::quota_live::spawn_reset_watcher(state.clone());
    if let Ok(st) = state.read() {
        st.network.spawn_initial_probe();
    }
    Router::new()
        .route("/", get(index))
        .route("/app.css", get(app_css))
        .route("/app.js", get(app_js))
        .route("/i18n_en.json", get(i18n_en_json))
        .route("/logos/{file}", get(logo_asset))
        .route("/healthz", get(healthz))
        .route("/v1/models", get(models_default))
        .route("/v1/responses", get(responses_ws_default).post(responses_default))
        .route("/v1/responses/compact", get(responses_ws_default).post(responses_default))
        .route("/v1/messages", post(messages_default))
        .route("/v1/messages/count_tokens", post(count_tokens_default))
        .route("/v1/chat/completions", post(chat_default))
        .route("/agg/{agg}/v1/models", get(models_default))
        .route("/agg/{agg}/v1/responses", get(responses_ws_default).post(responses_default))
        .route("/agg/{agg}/v1/responses/compact", get(responses_ws_default).post(responses_default))
        .route("/agg/{agg}/v1/messages", post(messages_default))
        .route("/agg/{agg}/v1/messages/count_tokens", post(count_tokens_default))
        .route("/agg/{agg}/v1/chat/completions", post(chat_default))
        .route("/api/overview", get(api_overview))
        .route("/api/usage", get(api_usage))
        .route("/api/quota", get(api_quota))
        .route("/api/official-quota", get(api_official_quota))
        .route("/api/quota/history", get(api_quota_history))
        .route("/api/requests", get(api_requests))
        .route("/api/bindings", get(api_bindings))
        .route("/api/presets", get(api_presets))
        .route("/api/network", get(api_network).put(api_network_save))
        .route("/api/network/probe", post(api_network_probe))
        .route("/api/config", get(api_config).put(api_config_save))
        .route("/api/providers", post(api_provider_create))
        .route("/api/providers/fetch-models", post(api_provider_fetch_models))
        .route("/api/providers/{name}", put(api_provider_save).delete(api_provider_delete))
        .route("/api/aggregations", get(api_aggregations).post(api_aggregation_create))
        .route(
            "/api/aggregations/{id}/default-model-name",
            put(api_aggregation_default_name),
        )
        .route("/api/aggregations/{id}", put(api_aggregation_save).delete(api_aggregation_delete))
        .route("/api/agents", get(api_agents))
        .route("/api/agents/{id}/config", put(api_agent_config))
        .route("/api/agents/{id}/enable", post(api_agent_enable))
        .route("/api/agents/{id}/disable", post(api_agent_disable))
        .route("/api/accounts/{name}/enable", post(api_account_enable))
        .route("/api/accounts/{name}/disable", post(api_account_disable))
        .route("/api/accounts/{name}/cooldown/clear", post(api_account_clear_cooldown))
        .route("/api/quota/observe", post(api_quota_observe))
        .route("/api/quota/{name}/calibration/reset", post(api_quota_reset))
        .route("/api/maintenance/prune", post(api_maintenance_prune))
        .route("/api/pricing", put(api_pricing_save))
        .with_state(state)
}

async fn logo_asset(Path(file): Path<String>) -> Response {
    let (content_type, bytes): (&'static str, &'static [u8]) = match file.as_str() {
        "tierbend.png" => ("image/png", include_bytes!("../../web/logos/tierbend.png")),
        "claude.svg" | "claude-desktop.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/claude.svg"),
        ),
        "codex.svg" => ("image/svg+xml; charset=utf-8", include_bytes!("../../web/logos/codex.svg")),
        "openai.svg" => ("image/svg+xml; charset=utf-8", include_bytes!("../../web/logos/openai.svg")),
        "antigravity.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/antigravity.svg"),
        ),
        "provider-deepseek.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-deepseek.svg"),
        ),
        "provider-opencode-go.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-opencode-go.svg"),
        ),
        "provider-openai.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-openai.svg"),
        ),
        "provider-zhipu.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-zhipu.svg"),
        ),
        "provider-kimi.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-kimi.svg"),
        ),
        "provider-minimax.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-minimax.svg"),
        ),
        "provider-siliconflow.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-siliconflow.svg"),
        ),
        "provider-openrouter.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-openrouter.svg"),
        ),
        "provider-stepfun.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-stepfun.svg"),
        ),
        "provider-xiaomi-mimo.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-xiaomi-mimo.svg"),
        ),
        "provider-volcengine.png" => (
            "image/png",
            include_bytes!("../../web/logos/provider-volcengine.png"),
        ),
        "provider-ollama-cloud.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-ollama-cloud.svg"),
        ),
        "provider-ppio.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-ppio.svg"),
        ),
        "provider-qwen.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-qwen.svg"),
        ),
        "provider-novita.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-novita.svg"),
        ),
        "provider-anthropic.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-anthropic.svg"),
        ),
        "provider-github-copilot.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-github-copilot.svg"),
        ),
        "provider-command-code.svg" => (
            "image/svg+xml; charset=utf-8",
            include_bytes!("../../web/logos/provider-command-code.svg"),
        ),
        "provider-88api.png" => ("image/png", include_bytes!("../../web/logos/provider-88api.png")),
        _ => return (StatusCode::NOT_FOUND, "not found").into_response(),
    };
    let mut resp = Response::new(Body::from(bytes));
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    resp
}

async fn index(State(shared): State<SharedState>) -> Response {
    let state = snapshot(&shared);
    let setting = state.cfg.server.language.clone();
    let effective = crate::i18n::resolve_language(&setting).code();
    let boot = serde_json::json!({
        "setting": setting,
        "language": effective,
        "system_locale": crate::i18n::system_locale(),
    });
    let inject = format!(
        "<script>window.__TIERBEND_I18N__ = {};</script>",
        boot
    );
    let html = INDEX_HTML.replace("<!--TB_I18N-->", &inject);
    let mut resp = Html(html).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    resp
}

async fn app_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        APP_CSS,
    )
        .into_response()
}

async fn app_js() -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        APP_JS,
    )
        .into_response()
}

async fn i18n_en_json() -> Response {
    (
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        I18N_EN_JSON,
    )
        .into_response()
}

// ================================================================ 基础工具

fn headers_to_map(headers: &HeaderMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (name, value) in headers.iter() {
        let key = name.as_str().to_lowercase();
        let val = value.to_str().unwrap_or("").to_string();
        out.entry(key).or_insert(val);
    }
    out
}

pub fn check_client_key(cfg: &Config, headers: &HeaderMap) -> bool {
    if cfg.server.client_keys.is_empty() {
        return true;
    }
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mut token = if auth.len() >= 7 && auth[..7].eq_ignore_ascii_case("bearer ") {
        auth[7..].trim().to_string()
    } else {
        String::new()
    };
    if token.is_empty() {
        token = headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_string();
    }
    cfg.server.client_keys.iter().any(|k| k == &token)
}

fn bearer_token(headers: &HeaderMap) -> String {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth.len() >= 7 && auth[..7].eq_ignore_ascii_case("bearer ") {
        auth[7..].trim().to_string()
    } else {
        String::new()
    }
}

/// 请求是否携带 Codex 自己的官方 ChatGPT 登录凭据（只读 ~/.codex/auth.json 比对）。
fn is_codex_official_token(state: &AppState, headers: &HeaderMap) -> bool {
    let token = bearer_token(headers);
    if token.is_empty() {
        return false;
    }
    state
        .agents
        .codex_official_auth()
        .map(|a| a.access_token == token)
        .unwrap_or(false)
}

pub fn check_admin(cfg: &Config, headers: &HeaderMap) -> bool {
    if cfg.server.dashboard_token.is_empty() {
        return true;
    }
    headers
        .get("x-pool-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s == cfg.server.dashboard_token)
        .unwrap_or(false)
}

fn anthropic_error_type(status: u16, etype: &str) -> &'static str {
    if matches!(etype, "permission_error" | "not_found_error" | "invalid_request_error") {
        // 已是合法 Anthropic error.type，原样保留
        match etype {
            "permission_error" => "permission_error",
            "not_found_error" => "not_found_error",
            _ => "invalid_request_error",
        }
    } else if matches!(etype, "pool_overloaded" | "pool_unavailable") {
        "overloaded_error"
    } else if status == 401 {
        "authentication_error"
    } else if status == 429 {
        "rate_limit_error"
    } else if status == 404 {
        "not_found_error"
    } else if status >= 500 {
        "api_error"
    } else {
        "invalid_request_error"
    }
}

fn api_error(
    protocol: Protocol,
    status: u16,
    message: impl Into<String>,
    etype: &str,
    code: &str,
    extra_headers: &[(&str, &str)],
) -> Response {
    let raw: String = message.into();
    let message = crate::i18n::translate(crate::i18n::active(), &raw);
    let payload = match protocol {
        Protocol::Anthropic => json!({
            "type": "error",
            "error": {"type": anthropic_error_type(status, etype), "message": message}
        }),
        Protocol::Responses | Protocol::Chat => json!({
            "error": {
                "message": message,
                "type": etype,
                "code": if code.is_empty() { Value::Null } else { Value::String(code.to_string()) }
            }
        }),
    };
    let mut resp = (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST), Json(payload)).into_response();
    for (k, v) in extra_headers {
        if let (Ok(name), Ok(val)) = (
            header::HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            resp.headers_mut().insert(name, val);
        }
    }
    resp
}

fn decode_json_object(raw: &[u8]) -> Result<Value, String> {
    let trimmed = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let value: Value = serde_json::from_slice(trimmed).map_err(|e| format!("body 不是合法 JSON: {e}"))?;
    if !value.is_object() {
        return Err("body 必须是 JSON 对象".into());
    }
    Ok(value)
}

enum BodyDecodeError {
    Unsupported(String),
    Invalid(String),
    TooLarge,
}

fn read_decompressed<R: Read>(reader: R, limit: usize) -> Result<Vec<u8>, BodyDecodeError> {
    let mut out = Vec::new();
    let mut limited = reader.take(limit as u64 + 1);
    limited
        .read_to_end(&mut out)
        .map_err(|e| BodyDecodeError::Invalid(e.to_string()))?;
    if out.len() > limit {
        return Err(BodyDecodeError::TooLarge);
    }
    Ok(out)
}

fn decode_content_encoded(
    mut data: Vec<u8>,
    headers: &HeaderMap,
    limit: usize,
) -> Result<Vec<u8>, BodyDecodeError> {
    let mut encodings: Vec<String> = Vec::new();
    for value in headers.get_all(header::CONTENT_ENCODING).iter() {
        let Ok(text) = value.to_str() else { continue };
        for part in text.split(',') {
            let enc = part.trim().to_ascii_lowercase();
            if !enc.is_empty() && enc != "identity" {
                encodings.push(enc);
            }
        }
    }
    for enc in encodings.into_iter().rev() {
        data = match enc.as_str() {
            "zstd" => {
                let decoder = zstd::stream::read::Decoder::new(&data[..])
                    .map_err(|e| BodyDecodeError::Invalid(format!("zstd: {e}")))?;
                read_decompressed(decoder, limit)?
            }
            "gzip" | "x-gzip" => read_decompressed(flate2::read::GzDecoder::new(&data[..]), limit)?,
            "deflate" => {
                let zlib = read_decompressed(flate2::read::ZlibDecoder::new(&data[..]), limit);
                match zlib {
                    Ok(v) => v,
                    Err(BodyDecodeError::TooLarge) => return Err(BodyDecodeError::TooLarge),
                    Err(_) => read_decompressed(flate2::read::DeflateDecoder::new(&data[..]), limit)?,
                }
            }
            "br" => read_decompressed(brotli::Decompressor::new(&data[..], 4096), limit)?,
            other => return Err(BodyDecodeError::Unsupported(other.to_string())),
        };
    }
    Ok(data)
}

async fn read_json_body(
    state: &AppState,
    headers: &HeaderMap,
    body: Body,
    protocol: Protocol,
) -> Result<(Value, Vec<u8>, AdmissionGuard), Response> {
    let max_body = state.cfg.server.max_body_mb.saturating_mul(1024 * 1024);
    let declared: usize = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if declared > max_body {
        return Err(api_error(
            protocol,
            413,
            format!("请求体超过上限 {}MB", state.cfg.server.max_body_mb),
            "invalid_request_error",
            "payload_too_large",
            &[],
        ));
    }
    let mut guard = match state.admission.try_enter(declared.min(max_body)) {
        Ok(g) => g,
        Err(reason) => {
            return Err(api_error(
                protocol,
                503,
                reason,
                "pool_overloaded",
                "overloaded",
                &[("Retry-After", "5")],
            ));
        }
    };
    let bytes = match axum::body::to_bytes(body, max_body).await {
        Ok(b) => b,
        Err(_) => {
            return Err(api_error(
                protocol,
                413,
                format!("请求体超过上限 {}MB", state.cfg.server.max_body_mb),
                "invalid_request_error",
                "payload_too_large",
                &[],
            ));
        }
    };
    let actual = bytes.len();
    if actual > declared {
        if let Err(reason) = guard.add_bytes(actual - declared) {
            return Err(api_error(
                protocol,
                503,
                reason,
                "pool_overloaded",
                "overloaded",
                &[("Retry-After", "5")],
            ));
        }
    }
    let decoded = match decode_content_encoded(bytes.to_vec(), headers, max_body) {
        Ok(v) => v,
        Err(BodyDecodeError::Unsupported(enc)) => {
            return Err(api_error(
                protocol,
                415,
                format!("不支持的请求压缩编码: {enc}"),
                "invalid_request_error",
                "unsupported_content_encoding",
                &[],
            ))
        }
        Err(BodyDecodeError::Invalid(e)) => {
            return Err(api_error(
                protocol,
                400,
                format!("请求体解压失败: {e}"),
                "invalid_request_error",
                "invalid_content_encoding",
                &[],
            ))
        }
        Err(BodyDecodeError::TooLarge) => {
            return Err(api_error(
                protocol,
                413,
                format!("解压后请求体超过上限 {}MB", state.cfg.server.max_body_mb),
                "invalid_request_error",
                "payload_too_large",
                &[],
            ))
        }
    };
    let reserved = declared.max(actual);
    if decoded.len() > reserved {
        if let Err(reason) = guard.add_bytes(decoded.len() - reserved) {
            return Err(api_error(
                protocol,
                503,
                reason,
                "pool_overloaded",
                "overloaded",
                &[("Retry-After", "5")],
            ));
        }
    }
    let raw = decoded;
    let payload = match decode_json_object(&raw) {
        Ok(v) => v,
        Err(msg) => {
            return Err(api_error(
                protocol,
                400,
                msg,
                "invalid_request_error",
                "invalid_json",
                &[],
            ))
        }
    };
    Ok((payload, raw, guard))
}

// ================================================================ 聚合作用域

fn aggregation_from_uri(uri: &axum::http::Uri) -> Option<String> {
    let mut parts = uri.path().trim_start_matches('/').split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("agg"), Some(id), Some("v1")) if !id.is_empty() => Some(id.to_string()),
        _ => None,
    }
}

fn aggregation_scope(
    state: &AppState,
    uri: &axum::http::Uri,
    protocol: Protocol,
) -> Result<Option<String>, Response> {
    let Some(id) = aggregation_from_uri(uri) else {
        return Ok(None);
    };
    if !state.cfg.aggregation_exists(&id) {
        return Err(api_error(
            protocol,
            404,
            format!("未找到聚合: {id}"),
            "invalid_request_error",
            "aggregation_not_found",
            &[],
        ));
    }
    if Config::is_default_aggregation(&id) {
        Ok(None)
    } else {
        Ok(Some(id))
    }
}

/// 去掉 Claude 客户端可能附加的 `[1m]` 1M 上下文标记（大小写不敏感）。
fn strip_one_m_suffix(model: &str) -> &str {
    let trimmed = model.trim();
    if trimmed.len() >= 4
        && trimmed.is_char_boundary(trimmed.len() - 4)
        && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case("[1m]")
    {
        trimmed[..trimmed.len() - 4].trim_end()
    } else {
        trimmed
    }
}

/// 识别 Claude 角色型模型名：既覆盖现行 `claude-{role}-*`，也覆盖旧代际
/// `claude-3-5-sonnet-*` / `claude-sonnet-4-5-*` 等命名（带 `anthropic/` 前缀亦可）。
/// 只要 `claude-` 开头且包含角色关键词就归入对应槽位；不含角色词（如 mythos）返回 None。
pub(crate) fn claude_route_role(id: &str) -> Option<&'static str> {
    let lower = id.trim().to_ascii_lowercase();
    let body = lower.strip_prefix("anthropic/").unwrap_or(&lower);
    if !body.starts_with("claude-") {
        return None;
    }
    // 与 CC Switch 角色分类同序（opus → haiku → fable → sonnet），避免多词命中时串档。
    for family in ["opus", "haiku", "fable", "sonnet"] {
        if body.contains(family) {
            return Some(match family {
                "opus" => "opus",
                "haiku" => "haiku",
                "fable" => "fable",
                _ => "sonnet",
            });
        }
    }
    None
}

/// Claude Code 请求识别：真实 Claude Code 会带 `User-Agent: claude-cli/...` 与
/// `x-app: cli`；Claude Desktop 的网关请求走桌面端 UA。槽位映射按来源分别读取各自已保存配置。
fn claude_client_hint(headers: &HeaderMap) -> Option<&'static str> {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let xapp = headers
        .get("x-app")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ua.contains("claude-cli") || xapp.eq_ignore_ascii_case("cli") {
        Some("claude-code")
    } else {
        None
    }
}

/// 把客户端模型名解析成当前聚合内的真实路由别名；兼容默认模型可读名、
/// Tierbend 聚合模型 id（Claude Code `tb-claude-<slug>` / Desktop `claude-fable-tb-<6位>`）。
/// 官方模型名不在这里兜底成池内模型（由 `handle_messages` 分类后透明直通官方）。
fn resolve_route_alias(
    state: &AppState,
    model: &str,
    scope: Option<&str>,
    _agent_hint: Option<&str>,
) -> String {
    let cfg = &state.cfg;
    let raw = model.trim();
    let no_suffix = strip_one_m_suffix(raw);
    let direct = cfg.resolve_model_name(no_suffix, scope);
    if cfg.route_for_aggregation(&direct, scope).is_some()
        || cfg.route_for_aggregation(raw, scope).is_some()
    {
        return direct;
    }
    let id = no_suffix.strip_prefix("anthropic/").unwrap_or(no_suffix);
    if crate::agents::is_claude_agg_model_id(id) {
        if let Some(decoded) = crate::agents::resolve_claude_agg_model(cfg, scope, id) {
            return decoded;
        }
    }
    // 未命中池内路由时直接按官方模型名/原名交回调用方（官方直通只接受明确的 Claude 模型）。
    id.to_string()
}

// ================================================================ 模型清单

fn model_items(models: &[String]) -> Vec<Value> {
    models
        .iter()
        .map(|m| {
            json!({
                "id": m,
                "object": "model",
                "type": "model",
                "created": 0,
                "created_at": "1970-01-01T00:00:00Z",
                "owned_by": "tierbend",
                "display_name": m,
            })
        })
        .collect()
}

fn models_payload(models: &[String]) -> Value {
    let data = model_items(models);
    let first = data.first().and_then(|v| v.get("id")).cloned().unwrap_or(Value::Null);
    let last = data.last().and_then(|v| v.get("id")).cloned().unwrap_or(Value::Null);
    json!({
        "object": "list",
        "data": data,
        "has_more": false,
        "first_id": first,
        "last_id": last,
    })
}

/// Claude Code 开启 `CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1` 时会请求
/// `GET /v1/models?limit=1000` 且带 `anthropic-version`（Anthropic SDK 形状）。Codex 请求
/// 不带该头，而是带 `client_version` 或空查询。按 CC Switch 的识别方式区分两种响应形状。
fn is_anthropic_model_discovery(uri: &axum::http::Uri, headers: &HeaderMap) -> bool {
    if headers.contains_key("anthropic-version") {
        return true;
    }
    let query = uri.query().unwrap_or_default();
    let has = |name: &str| {
        query
            .split('&')
            .any(|pair| pair.split('=').next() == Some(name))
    };
    has("limit") && !has("client_version")
}

fn anthropic_models_payload(models: &[String]) -> Value {
    let data: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "type": "model",
                "id": m,
                "display_name": m,
                "description": "Tierbend 聚合模型",
                "created_at": "2026-01-01T00:00:00Z",
            })
        })
        .collect();
    let first = data.first().and_then(|v| v.get("id")).cloned().unwrap_or(Value::Null);
    let last = data.last().and_then(|v| v.get("id")).cloned().unwrap_or(Value::Null);
    json!({
        "data": data,
        "has_more": false,
        "first_id": first,
        "last_id": last,
    })
}

async fn models_default(
    State(shared): State<SharedState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    let scope = match aggregation_scope(&state, &uri, Protocol::Responses) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if check_client_key(&state.cfg, &headers) {
        let models: Vec<String> = state.cfg.aggregation_models_external(scope.as_deref());
        if is_anthropic_model_discovery(&uri, &headers) {
            return Json(anthropic_models_payload(&models)).into_response();
        }
        return Json(models_payload(&models)).into_response();
    }
    if is_codex_official_token(&state, &headers) {
        return forward_codex_official_models(&state, &uri, &headers).await;
    }
    api_error(Protocol::Responses, 401, "本地密钥无效", "authentication_error", "unauthorized", &[])
}

// ================================================================ 请求入口（单一 /v1 聚合池）

async fn responses_default(
    State(shared): State<SharedState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    handle_responses(state, headers, body, uri).await
}

async fn handle_responses(
    state: AppState,
    headers: HeaderMap,
    body: Body,
    uri: axum::http::Uri,
) -> Response {
    let protocol = Protocol::Responses;
    let scope = match aggregation_scope(&state, &uri, protocol) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let official_token = is_codex_official_token(&state, &headers);
    if !check_client_key(&state.cfg, &headers) && !official_token {
        return api_error(protocol, 401, "本地密钥无效", "authentication_error", "unauthorized", &[]);
    }
    let (mut payload, raw, guard) = match read_json_body(&state, &headers, body, protocol).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if official_token {
        let model = payload
            .get("model")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if !model.is_empty() {
            let resolved = resolve_route_alias(
                &state,
                model,
                scope.as_deref(),
                claude_client_hint(&headers),
            );
            if !state.cfg.routes.contains_key(&resolved) {
                let sequential = wants_sequential_reasoning(&payload);
                let started = Instant::now();
                let meta = official_log_meta(
                    &state,
                    &headers,
                    &payload,
                    model,
                    scope.as_deref(),
                    protocol,
                    uri.path().ends_with("/compact"),
                    started,
                );
                return forward_codex_official_responses(
                    state, &uri, headers, raw, guard, sequential, meta,
                )
                .await;
            }
        }
    }
    // 缺省模型回落到当前聚合的默认模型（或第一条路由）；此时不再走原始字节透传
    let mut raw_opt = Some(raw);
    let has_model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !has_model {
        if let Some(dm) = state.cfg.aggregation_default_model(scope.as_deref()) {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("model".into(), Value::String(dm));
            }
            raw_opt = None;
        }
    }
    dispatch(state, headers, payload, raw_opt, protocol, guard, scope.as_deref()).await
}

// ================================================================ Responses WebSocket（Codex 新版默认优先 ws://）

/// 单条 WS 连接里保留的响应链。Codex 的 Responses WebSocket 传输在后续请求里只发增量
/// `input`，并带 `previous_response_id` 指向上一条 `response.completed.response.id`；
/// 池内上游（尤其 Chat 协议供应商）与本地 HTTP 转发都要求完整对话，因此这里按连接
/// 缓存最近几条完整 input + 输出项，收到续写请求时拼回完整 input 再交给通用调度链路。
#[derive(Clone)]
struct WsChainEntry {
    response_id: String,
    input: Vec<Value>,
    output: Vec<Value>,
}

#[derive(Default)]
struct WsChainStore {
    entries: VecDeque<WsChainEntry>,
}

const WS_CHAIN_LIMIT: usize = 4;

impl WsChainStore {
    fn find(&self, response_id: &str) -> Option<&WsChainEntry> {
        self.entries.iter().rev().find(|e| e.response_id == response_id)
    }

    fn remember(&mut self, response_id: String, input: Vec<Value>, output: Vec<Value>) {
        if response_id.is_empty() {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|e| e.response_id == response_id) {
            self.entries.remove(pos);
        }
        self.entries.push_back(WsChainEntry {
            response_id,
            input,
            output,
        });
        while self.entries.len() > WS_CHAIN_LIMIT {
            self.entries.pop_front();
        }
    }
}

fn ws_input_items(value: &Value) -> Vec<Value> {
    match value.get("input") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(text)) => vec![json!({
            "role": "user",
            "content": [{"type": "input_text", "text": text}]
        })],
        _ => Vec::new(),
    }
}

async fn ws_send_json(tx: &mpsc::Sender<WsMessage>, value: &Value) -> bool {
    match serde_json::to_string(value) {
        Ok(text) => tx.send(WsMessage::Text(text.into())).await.is_ok(),
        Err(_) => false,
    }
}

fn ws_error_frame(status: u16, etype: &str, code: &str, message: &str) -> Value {
    json!({
        "type": "error",
        "status": status,
        "error": {
            "type": etype,
            "code": code,
            "message": message,
            "headers": {}
        }
    })
}

fn ws_error_frame_from_body(status: u16, bytes: &[u8]) -> Value {
    let parsed = serde_json::from_slice::<Value>(bytes).ok();
    let error = parsed
        .as_ref()
        .and_then(|v| v.get("error"))
        .cloned()
        .unwrap_or(Value::Null);
    let message = error
        .get("message")
        .and_then(|v| v.as_str())
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|v| v.get("message"))
                .and_then(|v| v.as_str())
        })
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(bytes).chars().take(1024).collect());
    let etype = error
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("api_error");
    let code = error
        .get("code")
        .and_then(|v| v.as_str())
        .unwrap_or("upstream_error");
    ws_error_frame(status, etype, code, &message)
}

async fn responses_ws_default(
    State(shared): State<SharedState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let state = snapshot(&shared);
    let protocol = Protocol::Responses;
    let scope = match aggregation_scope(&state, &uri, protocol) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let official_token = is_codex_official_token(&state, &headers);
    if !check_client_key(&state.cfg, &headers) && !official_token {
        return api_error(protocol, 401, "本地密钥无效", "authentication_error", "unauthorized", &[]);
    }
    // 升级握手头（sec-websocket-* 等）只属于本机 WS 连接，不透传给上游调度/官方转发。
    let mut ws_headers = HeaderMap::new();
    for (name, value) in headers.iter() {
        if name.as_str().starts_with("sec-websocket-") {
            continue;
        }
        ws_headers.append(name.clone(), value.clone());
    }
    ws.on_upgrade(move |socket| {
        serve_responses_ws(state, ws_headers, uri, scope, official_token, socket)
    })
}

async fn serve_responses_ws(
    state: AppState,
    headers: HeaderMap,
    uri: axum::http::Uri,
    scope: Option<String>,
    official_token: bool,
    socket: WebSocket,
) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<WsMessage>(256);
    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    let chains = Arc::new(Mutex::new(WsChainStore::default()));
    let mut active: Option<(tokio::task::JoinHandle<()>, watch::Sender<bool>)> = None;

    while let Some(msg) = stream.next().await {
        let Ok(msg) = msg else { break };
        match msg {
            WsMessage::Text(text) => {
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                    let frame = ws_error_frame(
                        400,
                        "invalid_request_error",
                        "invalid_json",
                        "WebSocket 消息不是合法 JSON",
                    );
                    let _ = ws_send_json(&tx, &frame).await;
                    continue;
                };
                match value.get("type").and_then(|v| v.as_str()) {
                    Some("response.create") => {
                        // Codex 同一连接上串行发 response.create；异常并发时也等前一个收尾。
                        if let Some((handle, _)) = active.take() {
                            let _ = handle.await;
                        }
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        let task_state = state.clone();
                        let task_headers = headers.clone();
                        let task_uri = uri.clone();
                        let task_scope = scope.clone();
                        let task_chains = Arc::clone(&chains);
                        let task_tx = tx.clone();
                        let handle = tokio::spawn(async move {
                            handle_ws_response_create(
                                task_state,
                                task_headers,
                                task_uri,
                                task_scope,
                                official_token,
                                task_chains,
                                task_tx,
                                cancel_rx,
                                value,
                            )
                            .await;
                        });
                        active = Some((handle, cancel_tx));
                    }
                    Some("response.interrupt") => {
                        let reply_id = value
                            .get("response_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let running = active
                            .as_ref()
                            .map(|(handle, _)| !handle.is_finished())
                            .unwrap_or(false);
                        if running {
                            if let Some((_, cancel_tx)) = active.as_ref() {
                                let _ = cancel_tx.send(true);
                            }
                            let _ = ws_send_json(
                                &tx,
                                &json!({
                                    "type": "response.interrupt.accepted",
                                    "response_id": reply_id
                                }),
                            )
                            .await;
                        } else {
                            let _ = ws_send_json(
                                &tx,
                                &json!({
                                    "type": "response.interrupt.failed",
                                    "response_id": reply_id
                                }),
                            )
                            .await;
                        }
                    }
                    _ => {
                        // 未知帧类型忽略，保持连接可复用。
                    }
                }
            }
            WsMessage::Close(_) => break,
            WsMessage::Binary(_) | WsMessage::Ping(_) | WsMessage::Pong(_) => {}
        }
    }

    if let Some((handle, cancel_tx)) = active.take() {
        let _ = cancel_tx.send(true);
        let _ = handle.await;
    }
    drop(tx);
    let _ = writer.await;
}

#[allow(clippy::too_many_arguments)]
async fn handle_ws_response_create(
    state: AppState,
    headers: HeaderMap,
    uri: axum::http::Uri,
    scope: Option<String>,
    official_token: bool,
    chains: Arc<Mutex<WsChainStore>>,
    tx: mpsc::Sender<WsMessage>,
    cancel: watch::Receiver<bool>,
    payload: Value,
) {
    let is_warmup = payload.get("generate").and_then(|v| v.as_bool()) == Some(false);
    let mut model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    // 构造发给通用链路/上游的完整请求体：去掉 WS 专用字段，若带 previous_response_id
    // 则把缓存链里的输入与输出项拼回完整 input（池内上游不接受 previous_response_id）。
    let mut gen_payload = payload.clone();
    if let Some(obj) = gen_payload.as_object_mut() {
        obj.remove("type");
        obj.remove("generate");
        obj.remove("previous_response_id");
        obj.insert("stream".into(), Value::Bool(true));
    }
    if model.is_empty() {
        if let Some(default_model) = state.cfg.aggregation_default_model(scope.as_deref()) {
            if let Some(obj) = gen_payload.as_object_mut() {
                obj.insert("model".into(), Value::String(default_model.clone()));
            }
            model = default_model;
        }
    }
    let prev_id = payload
        .get("previous_response_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(prev_id) = prev_id.as_deref() {
        let chain = chains.lock().unwrap().find(prev_id).cloned();
        let Some(entry) = chain else {
            // 与 OpenAI 行为一致：找不到上一条链时让 Codex 重新发完整请求，而不是只发增量导致上下文缺失。
            let frame = json!({
                "type": "error",
                "error": {
                    "code": "previous_response_not_found",
                    "message": "Previous response was not found. Retrying the full request."
                }
            });
            let _ = ws_send_json(&tx, &frame).await;
            return;
        };
        let mut full = entry.input;
        full.extend(entry.output);
        match gen_payload.get("input") {
            Some(Value::Array(items)) => full.extend(items.iter().cloned()),
            Some(Value::String(text)) => full.push(json!({
                "role": "user",
                "content": [{"type": "input_text", "text": text}]
            })),
            _ => {}
        }
        if let Some(obj) = gen_payload.as_object_mut() {
            obj.insert("input".into(), Value::Array(full));
        }
    }
    let input_items = ws_input_items(&gen_payload);
    // compaction_trigger 只是请求控制项，不属于持久历史（Codex 自己也不会把它写回 input），
    // 不能存进 WS 续写链，否则续写拼回的完整 input 会被误判为又一次压缩。
    let mut chain_input_items = input_items.clone();
    chain_input_items.retain(|item| {
        item.get("type").and_then(|v| v.as_str()) != Some("compaction_trigger")
    });

    // `generate: false` 是 Codex 建连预热（不产生推理），直接回完成事件并记住链。
    if is_warmup {
        let resp_id = format!("resp_ws_warmup_{}", uuid::Uuid::new_v4().simple());
        let created_at = chrono::Utc::now().timestamp();
        let created_resp = json!({
            "id": resp_id,
            "object": "response",
            "created_at": created_at,
            "status": "in_progress",
            "model": model,
            "output": []
        });
        let completed_resp = json!({
            "id": resp_id,
            "object": "response",
            "created_at": created_at,
            "status": "completed",
            "model": model,
            "output": [],
            "usage": {
                "input_tokens": 0,
                "input_tokens_details": {"cached_tokens": 0},
                "output_tokens": 0,
                "output_tokens_details": {"reasoning_tokens": 0},
                "total_tokens": 0
            }
        });
        chains.lock().unwrap().remember(resp_id.clone(), chain_input_items, Vec::new());
        let _ = ws_send_json(
            &tx,
            &json!({"type": "response.created", "response": created_resp}),
        )
        .await;
        let _ = ws_send_json(
            &tx,
            &json!({"type": "response.completed", "response": completed_resp}),
        )
        .await;
        return;
    }

    let forward_official = official_token
        && !model.is_empty()
        && {
            let resolved = resolve_route_alias(
                &state,
                &model,
                scope.as_deref(),
                claude_client_hint(&headers),
            );
            !state.cfg.routes.contains_key(&resolved)
        };

    let body_len = gen_payload.to_string().len();
    let max_body = state.cfg.server.max_body_mb.saturating_mul(1024 * 1024);
    if body_len > max_body {
        let frame = ws_error_frame(
            413,
            "invalid_request_error",
            "payload_too_large",
            &format!("请求体超过上限 {}MB", state.cfg.server.max_body_mb),
        );
        let _ = ws_send_json(&tx, &frame).await;
        return;
    }
    let guard = match state.admission.try_enter(body_len) {
        Ok(g) => g,
        Err(reason) => {
            let frame = ws_error_frame(503, "pool_overloaded", "overloaded", &reason);
            let _ = ws_send_json(&tx, &frame).await;
            return;
        }
    };

    let resp = if forward_official {
        let mut fwd_headers = headers.clone();
        if !fwd_headers.contains_key(header::CONTENT_TYPE) {
            fwd_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }
        let sequential = wants_sequential_reasoning(&gen_payload);
        let started = Instant::now();
        let meta = official_log_meta(
            &state,
            &fwd_headers,
            &gen_payload,
            &model,
            scope.as_deref(),
            Protocol::Responses,
            uri.path().ends_with("/compact"),
            started,
        );
        let body = gen_payload.to_string().into_bytes();
        forward_codex_official_responses(
            state.clone(),
            &uri,
            fwd_headers,
            body,
            guard,
            sequential,
            meta,
        )
        .await
    } else {
        dispatch(
            state.clone(),
            headers.clone(),
            gen_payload.clone(),
            None,
            Protocol::Responses,
            guard,
            scope.as_deref(),
        )
        .await
    };

    let status = resp.status();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    if status == StatusCode::OK && content_type.contains("text/event-stream") {
        bridge_ws_sse(resp, chains, tx, cancel, chain_input_items).await;
        return;
    }

    // 非 SSE：可能是上游忽略 stream 的 JSON 响应，或错误 JSON。
    let bytes = match axum::body::to_bytes(resp.into_body(), 64 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            let frame = ws_error_frame(
                502,
                "upstream_error",
                "upstream_read_failed",
                &format!("读取上游响应失败: {e}"),
            );
            let _ = ws_send_json(&tx, &frame).await;
            return;
        }
    };
    if status.is_success() {
        if let Ok(json_value) = serde_json::from_slice::<Value>(&bytes) {
            if json_value.get("object").and_then(|v| v.as_str()) == Some("response")
                || json_value.get("output").is_some()
            {
                send_ws_response_json(&json_value, &chains, &tx, chain_input_items).await;
                return;
            }
        }
    }
    let frame = ws_error_frame_from_body(status.as_u16(), &bytes);
    let _ = ws_send_json(&tx, &frame).await;
}

async fn send_ws_response_json(
    resp_json: &Value,
    chains: &Arc<Mutex<WsChainStore>>,
    tx: &mpsc::Sender<WsMessage>,
    input_items: Vec<Value>,
) {
    let mut resp_id = resp_json
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if resp_id.is_empty() {
        resp_id = format!("resp_ws_{}", uuid::Uuid::new_v4().simple());
    }
    let mut created = resp_json.clone();
    if let Some(obj) = created.as_object_mut() {
        obj.insert("id".into(), Value::String(resp_id.clone()));
        obj.insert("status".into(), Value::String("in_progress".into()));
        obj.insert("output".into(), Value::Array(Vec::new()));
    }
    let _ = ws_send_json(
        tx,
        &json!({"type": "response.created", "response": created}),
    )
    .await;
    let mut output_items = Vec::new();
    if let Some(items) = resp_json.get("output").and_then(|v| v.as_array()) {
        for (index, item) in items.iter().enumerate() {
            output_items.push(item.clone());
            let _ = ws_send_json(
                tx,
                &json!({
                    "type": "response.output_item.done",
                    "output_index": index,
                    "item": item
                }),
            )
            .await;
        }
    }
    let mut completed = resp_json.clone();
    if let Some(obj) = completed.as_object_mut() {
        obj.insert("id".into(), Value::String(resp_id.clone()));
    }
    let _ = ws_send_json(
        tx,
        &json!({"type": "response.completed", "response": completed}),
    )
    .await;
    chains
        .lock()
        .unwrap()
        .remember(resp_id, input_items, output_items);
}

async fn bridge_ws_sse(
    resp: Response,
    chains: Arc<Mutex<WsChainStore>>,
    tx: mpsc::Sender<WsMessage>,
    mut cancel: watch::Receiver<bool>,
    input_items: Vec<Value>,
) {
    let mut body_stream = resp.into_body().into_data_stream();
    let mut buf: Vec<u8> = Vec::new();
    let mut response_id: Option<String> = None;
    let mut output_items: Vec<Value> = Vec::new();
    let mut done = false;

    while !done {
        if *cancel.borrow() {
            break;
        }
        let next = tokio::select! {
            biased;
            _ = cancel.changed() => break,
            item = body_stream.next() => item,
        };
        let Some(item) = next else { break };
        let chunk = match item {
            Ok(chunk) => chunk,
            Err(e) => {
                let frame = ws_error_frame(
                    502,
                    "upstream_error",
                    "upstream_stream_error",
                    &format!("读取上游流失败: {e}"),
                );
                let _ = ws_send_json(&tx, &frame).await;
                break;
            }
        };
        buf.extend_from_slice(&chunk);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            let Some(rest) = text.strip_prefix("data:") else {
                continue;
            };
            let data = rest.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            let kind = event
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(id) = event.pointer("/response/id").and_then(|v| v.as_str()) {
                if !id.is_empty() {
                    response_id = Some(id.to_string());
                }
            }
            if kind == "response.output_item.done" {
                if let Some(item) = event.get("item") {
                    if item.is_object() {
                        output_items.push(item.clone());
                    }
                }
            }
            if kind == "error" {
                // Codex 对无 status 的 error 事件会静默忽略；补成带 status 的包装错误，
                // 让客户端立即按错误处理而不是等到 idle timeout。
                let frame = if event.get("status").is_some() {
                    event
                } else {
                    let message = event
                        .get("message")
                        .and_then(|v| v.as_str())
                        .or_else(|| event.pointer("/error/message").and_then(|v| v.as_str()))
                        .unwrap_or("上游流错误");
                    let code = event
                        .get("code")
                        .and_then(|v| v.as_str())
                        .or_else(|| event.pointer("/error/code").and_then(|v| v.as_str()))
                        .unwrap_or("upstream_stream_error");
                    ws_error_frame(502, "upstream_error", code, message)
                };
                let _ = ws_send_json(&tx, &frame).await;
                done = true;
                break;
            }
            if !ws_send_json(&tx, &event).await {
                done = true;
                break;
            }
            if matches!(
                kind.as_str(),
                "response.completed" | "response.incomplete" | "response.failed"
            ) {
                if matches!(kind.as_str(), "response.completed" | "response.incomplete") {
                    let rid = response_id.clone().unwrap_or_default();
                    if !rid.is_empty() {
                        let output = if output_items.is_empty() {
                            event
                                .pointer("/response/output")
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default()
                        } else {
                            output_items.clone()
                        };
                        chains
                            .lock()
                            .unwrap()
                            .remember(rid, input_items.clone(), output);
                    }
                }
                done = true;
                break;
            }
        }
    }
}

async fn messages_default(
    State(shared): State<SharedState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    handle_messages(state, headers, body, uri).await
}

async fn handle_messages(
    state: AppState,
    mut headers: HeaderMap,
    body: Body,
    uri: axum::http::Uri,
) -> Response {
    let protocol = Protocol::Anthropic;
    let scope = match aggregation_scope(&state, &uri, protocol) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if !check_client_key(&state.cfg, &headers) {
        return api_error(protocol, 401, "本地密钥无效", "authentication_error", "unauthorized", &[]);
    }
    let (mut payload, raw, guard) = match read_json_body(&state, &headers, body, protocol).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if detect_claude_subagent_marker(&payload) {
        headers.insert("x-tierbend-subagent", HeaderValue::from_static("1"));
    }
    // Claude 模型分类：
    // 1. 池内路由（含聚合 id 解码后的池路由）→ 原翻译/调度链路；
    // 2. 聚合模型 id 找不到对应池路由 → 400 不回落；
    // 3. 官方模型名（claude_route_role 非空且非聚合 id）→ 临时只读凭据透明直通 Anthropic。
    let raw_model = payload["model"].as_str().unwrap_or("").trim().to_string();
    if !raw_model.is_empty() {
        let no_suffix = strip_one_m_suffix(&raw_model);
        let id = no_suffix.strip_prefix("anthropic/").unwrap_or(no_suffix).to_string();
        let direct = state.cfg.resolve_model_name(no_suffix, scope.as_deref());
        if state.cfg.route_for_aggregation(&direct, scope.as_deref()).is_some()
            || state.cfg.route_for_aggregation(&raw_model, scope.as_deref()).is_some()
        {
            // 池内路由直接命中：沿用原路径
        } else if crate::agents::is_claude_agg_model_id(&id) {
            match crate::agents::resolve_claude_agg_model(&state.cfg, scope.as_deref(), &id) {
                Some(alias) => {
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert("model".into(), Value::String(alias));
                    }
                }
                None => {
                    return api_error(
                        protocol,
                        400,
                        format!("聚合模型不存在或不在当前聚合: {id}"),
                        "invalid_request_error",
                        "model_not_found",
                        &[],
                    );
                }
            }
        } else if claude_route_role(&id).is_some() {
            let started = Instant::now();
            let meta = official_log_meta(
                &state,
                &headers,
                &payload,
                strip_one_m_suffix(&raw_model),
                scope.as_deref(),
                protocol,
                false,
                started,
            );
            return forward_claude_official_messages(
                state,
                &uri,
                &headers,
                &payload,
                &raw,
                guard,
                scope.as_deref(),
                meta,
            )
            .await;
        }
    }
    let raw_alias = payload
        .get("model")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .or_else(|| state.cfg.aggregation_default_model(scope.as_deref()))
        .unwrap_or_default();
    let alias = resolve_route_alias(
        &state,
        &raw_alias,
        scope.as_deref(),
        claude_client_hint(&headers),
    );
    let responses_payload = match translate::anthropic_to_responses(&payload, &alias) {
        Ok(v) => v,
        Err(e) => {
            return api_error(
                protocol,
                400,
                e.0,
                "invalid_request_error",
                "unsupported_for_provider",
                &[],
            )
        }
    };
    dispatch(state, headers, responses_payload, None, protocol, guard, scope.as_deref()).await
}

async fn chat_default(
    State(shared): State<SharedState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    let protocol = Protocol::Chat;
    let scope = match aggregation_scope(&state, &uri, protocol) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if !check_client_key(&state.cfg, &headers) {
        return api_error(protocol, 401, "本地密钥无效", "authentication_error", "unauthorized", &[]);
    }
    let (payload, _raw, guard) = match read_json_body(&state, &headers, body, protocol).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let raw_alias = payload
        .get("model")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .or_else(|| state.cfg.aggregation_default_model(scope.as_deref()))
        .unwrap_or_default();
    let alias = resolve_route_alias(
        &state,
        &raw_alias,
        scope.as_deref(),
        claude_client_hint(&headers),
    );
    let responses_payload = match translate::chat_request_to_responses(&payload, &alias) {
        Ok(v) => v,
        Err(e) => {
            return api_error(protocol, 400, e.0, "invalid_request_error", "unsupported_for_provider", &[]);
        }
    };
    dispatch(state, headers, responses_payload, None, protocol, guard, scope.as_deref()).await
}

async fn count_tokens_default(
    State(shared): State<SharedState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    let protocol = Protocol::Anthropic;
    if let Err(resp) = aggregation_scope(&state, &uri, protocol) {
        return resp;
    }
    if !check_client_key(&state.cfg, &headers) {
        return api_error(protocol, 401, "本地密钥无效", "authentication_error", "unauthorized", &[]);
    }
    let (payload, _raw, _guard) = match read_json_body(&state, &headers, body, protocol).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let input_tokens = translate::estimate_anthropic_input_tokens(&payload);
    Json(json!({"input_tokens": input_tokens})).into_response()
}

// ================================================================ 调度与代理主链路

fn input_chars(payload: &Value) -> usize {
    let mut n = payload
        .get("input")
        .map(|v| v.to_string().chars().count())
        .unwrap_or(0);
    if let Some(instr) = payload.get("instructions").and_then(|v| v.as_str()) {
        n += instr.chars().count();
    }
    if let Some(messages) = payload.get("messages") {
        n += messages.to_string().chars().count();
    }
    n
}

fn usage_weight(
    cfg: &Config,
    account: &crate::config::AccountConfig,
    provider: &crate::config::ProviderConfig,
    alias: &str,
    upstream_model: &str,
    usage: &TokenUsage,
) -> f64 {
    let rates = cfg.price_for(alias, upstream_model);
    let mult = account
        .quota
        .as_ref()
        .and_then(|q| {
            q.model_multipliers
                .get(alias)
                .or_else(|| q.model_multipliers.get(upstream_model))
        })
        .copied()
        .unwrap_or(1.0);
    weighted_units(usage, rates, mult, provider.input_includes_cache)
}

fn usage_cost(
    cfg: &Config,
    provider: &crate::config::ProviderConfig,
    alias: &str,
    upstream_model: &str,
    usage: &TokenUsage,
) -> f64 {
    let rates = cfg.price_for(alias, upstream_model);
    raw_cost(usage, rates, provider.input_includes_cache)
}

fn new_input_tokens(provider: &crate::config::ProviderConfig, usage: &TokenUsage) -> i64 {
    uncached_input(usage, provider.input_includes_cache) as i64
}

/// 应用来源识别：UA 优先，无法判断时回落为入站协议名。
fn infer_app(inbound: &HashMap<String, String>, _payload: &Value, protocol: Protocol) -> String {
    let ua = inbound
        .get("user-agent")
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    let xapp = inbound
        .get("x-app")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if ua.contains("codex") {
        "Codex".into()
    } else if ua.contains("claude-cli") || ua.contains("claude-code") || xapp == "cli" {
        "Claude Code".into()
    } else if ua.contains("antigravity") || ua.contains("agy") {
        "Antigravity".into()
    } else if ua.contains("opencode") {
        "OpenCode".into()
    } else if ua.contains("zcode") {
        "ZCode".into()
    } else if ua.contains("claude-desktop")
        || ua.contains("claude desktop")
        || xapp.contains("desktop")
        || ua.contains("claude")
    {
        // Claude Code 已由 claude-cli/x-app: cli 识别；其余 Claude 客户端 UA 归为 Claude Desktop。
        "Claude Desktop".into()
    } else {
        match protocol {
            Protocol::Responses => "Responses",
            Protocol::Anthropic => "Anthropic",
            Protocol::Chat => "Chat",
        }
        .into()
    }
}

fn header_truthy(inbound: &HashMap<String, String>, name: &str) -> bool {
    inbound
        .get(name)
        .map(|v| {
            let s = v.trim().to_ascii_lowercase();
            !s.is_empty() && !matches!(s.as_str(), "0" | "false" | "no" | "off")
        })
        .unwrap_or(false)
}

/// Claude Code 的 Agent tool 会在 system / user 消息里注入 `__SUBAGENT_MARKER__`，
/// 或把子代理会话的 `metadata.user_id` 标成 `..._agent_...`（与 CC Switch 检测一致）。
fn detect_claude_subagent_marker(payload: &Value) -> bool {
    fn text_contains_marker(v: &Value) -> bool {
        match v {
            Value::String(s) => s.contains("__SUBAGENT_MARKER__"),
            Value::Array(items) => items.iter().any(text_contains_marker),
            Value::Object(map) => map.values().any(text_contains_marker),
            _ => false,
        }
    }
    if payload
        .get("system")
        .map(text_contains_marker)
        .unwrap_or(false)
    {
        return true;
    }
    let in_messages = payload
        .get("messages")
        .and_then(Value::as_array)
        .map(|msgs| {
            msgs.iter().any(|msg| {
                msg.get("role").and_then(Value::as_str) == Some("user")
                    && msg
                        .get("content")
                        .map(text_contains_marker)
                        .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if in_messages {
        return true;
    }
    payload
        .pointer("/metadata/user_id")
        .and_then(Value::as_str)
        .map(|s| s.contains("_agent_"))
        .unwrap_or(false)
}

/// 子 Agent 请求识别：Codex 子代理带 `x-openai-subagent` 头；Claude Code 带子代理标记；
/// 其它 Agent 可用 `x-pool-subagent` / `metadata.subagent` 显式标记。
fn detect_subagent_request(inbound: &HashMap<String, String>, payload: &Value) -> bool {
    if header_truthy(inbound, "x-openai-subagent")
        || header_truthy(inbound, "x-pool-subagent")
        || header_truthy(inbound, "x-tierbend-subagent")
    {
        return true;
    }
    if payload
        .pointer("/metadata/subagent")
        .map(|v| v.as_bool().unwrap_or(!v.is_null()))
        .unwrap_or(false)
    {
        return true;
    }
    detect_claude_subagent_marker(payload)
}

fn usage_from_responses_json(raw: &[u8]) -> Option<TokenUsage> {
    let value: Value = serde_json::from_slice(raw).ok()?;
    let usage = value.get("usage")?;
    if usage.is_null() {
        return None;
    }
    Some(TokenUsage::from_responses_usage(usage))
}

fn wants_sequential_reasoning(payload: &Value) -> bool {
    payload
        .get("stream_options")
        .and_then(|v| v.get("reasoning_summary_delivery"))
        .and_then(|v| v.as_str())
        == Some("sequential_cutoff")
}

async fn dispatch(
    state: AppState,
    headers: HeaderMap,
    mut payload: Value,
    _original_raw: Option<Vec<u8>>,
    protocol: Protocol,
    guard: AdmissionGuard,
    aggregation: Option<&str>,
) -> Response {
    let sequential_reasoning = wants_sequential_reasoning(&payload);
    let mut alias = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let resolved = resolve_route_alias(
        &state,
        &alias,
        aggregation,
        claude_client_hint(&headers),
    );
    if resolved != alias {
        alias = resolved;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("model".into(), Value::String(alias.clone()));
        }
    }
    let route = state.cfg.route_for_aggregation(&alias, aggregation);
    let Some(route) = route else {
        let known = state
            .cfg
            .aggregation_models_external(aggregation)
            .join(", ");
        return api_error(
            protocol,
            404,
            format!("未配置的模型: {}。可用模型: {}", if alias.is_empty() { "(空)" } else { &alias }, known),
            "invalid_request_error",
            "model_not_found",
            &[],
        );
    };
    let allowed_accounts = state.cfg.aggregation_allowed_accounts(aggregation);
    let inbound = headers_to_map(&headers);
    let subagent = detect_subagent_request(&inbound, &payload);
    let forced_account = inbound
        .get("x-pool-account")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let forced_provider = inbound
        .get("x-pool-provider")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(acc) = forced_account.as_deref() {
        match state.cfg.find_account(acc) {
            Some((prov, _)) => {
                if !route.targets.iter().any(|t| t.provider == prov.name) {
                    return api_error(
                        protocol,
                        400,
                        format!(
                            "x-pool-account 指定的账号 {acc} 所属供应商 {} 不在模型 {alias} 的路由中",
                            prov.name
                        ),
                        "invalid_request_error",
                        "override_not_in_route",
                        &[],
                    );
                }
                if allowed_accounts
                    .as_ref()
                    .map(|set| !set.contains(acc))
                    .unwrap_or(false)
                {
                    return api_error(
                        protocol,
                        400,
                        format!("x-pool-account 指定的账号 {acc} 不在当前聚合的账号范围内"),
                        "invalid_request_error",
                        "override_not_in_aggregation",
                        &[],
                    );
                }
                if let Some(fp) = forced_provider.as_deref() {
                    if fp != prov.name {
                        return api_error(
                            protocol,
                            400,
                            "x-pool-account 与 x-pool-provider 指向不同供应商",
                            "invalid_request_error",
                            "override_conflict",
                            &[],
                        );
                    }
                }
            }
            None => {
                return api_error(
                    protocol,
                    400,
                    format!("x-pool-account 指定了不存在的账号: {acc}"),
                    "invalid_request_error",
                    "override_unknown_account",
                    &[],
                );
            }
        }
    }
    if let Some(fp) = forced_provider.as_deref() {
        if !state.cfg.providers.contains_key(fp) {
            return api_error(
                protocol,
                400,
                format!("x-pool-provider 指定了不存在的供应商: {fp}"),
                "invalid_request_error",
                "override_unknown_provider",
                &[],
            );
        }
        if !route.targets.iter().any(|t| t.provider == fp) {
            return api_error(
                protocol,
                400,
                format!("x-pool-provider 指定的供应商 {fp} 不在模型 {alias} 的路由中"),
                "invalid_request_error",
                "override_not_in_route",
                &[],
            );
        }
    }
    let stream = payload.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
    let affinity_key = state.pool.affinity_key(&inbound, &payload);
    let session_id = headers
        .get("x-opencode-session")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if !affinity_key.is_empty() {
                let hash = fnv1a(affinity_key.as_bytes());
                format!("pool-{hash:016x}")
            } else {
                uuid::Uuid::new_v4().to_string()
            }
        });
    let config_compact = state.pool.is_compaction(&inbound, &payload);
    // Codex 远程压缩 V2 用 input 里的 compaction_trigger 控制项，第三方网关往往无法
    // 翻译；池内统一由 Tierbend 改为摘要请求，并在后续请求把 compaction 项还原为摘要上下文。
    let compaction_request = if protocol == Protocol::Responses {
        translate::prepare_responses_input_for_pool(&mut payload)
    } else {
        false
    };
    let is_compact = compaction_request || config_compact;
    let force_rebalance = inbound
        .get("x-pool-rebalance")
        .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false);
    let pending_rebalance = if affinity_key.is_empty() {
        false
    } else {
        state.store.take_rebalance(&affinity_key)
    };
    let rebalance = force_rebalance || pending_rebalance;
    let est_tokens = upstream::estimate_request_tokens(&payload);
    let in_chars = input_chars(&payload);
    let started = Instant::now();
    let mut attempts = 0usize;
    let mut attempt_trace: Vec<Value> = Vec::new();
    let mut last_decision = String::new();
    let mut translate_error: Option<String> = None;
    let mut exclude_accounts: HashSet<String> = HashSet::new();
    let exclude_providers: HashSet<String> = HashSet::new();
    let mut last_error = String::new();
    let max_attempts = state.cfg.pool.max_attempts.max(1);
    let agent = inbound
        .get("x-pool-agent")
        .cloned()
        .or_else(|| {
            payload
                .get("metadata")
                .and_then(|m| m.get("agent"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    let app = infer_app(&inbound, &payload, protocol);
    // 事件驱动：只对过期候选账号后台触发单飞探测，不阻塞调度；积分/本地估算不参与 tiered 调度。
    let route_accounts =
        state
            .pool
            .candidate_names_filtered(&route, allowed_accounts.as_ref());
    // 冷启动（尚无任何实时额度快照）时等待一次首批探测，避免首请求误选已耗尽账号；
    // 已有缓存的过期刷新完全后台进行，不阻塞热路径。
    let cold = route_accounts.iter().any(|name| {
        state.pool.live_fetched_at(name).is_none()
            && state.pool.live_probe_failures(name) == 0
            && crate::quota_live::account_probe_supported(&state.cfg, name)
    });
    let refresh_handle = crate::quota_live::refresh_if_stale_bg(
        Arc::clone(&state.cfg),
        Arc::clone(&state.pool),
        Arc::clone(&state.network),
        Some(Arc::clone(&state.store)),
        route_accounts,
        false,
    );
    if cold {
        if let Some(handle) = refresh_handle {
            let wait = Duration::from_secs_f64(
                state.cfg.quota_live.probe_timeout_seconds.clamp(0.2, 10.0) + 0.5,
            );
            let _ = tokio::time::timeout(wait, handle).await;
        }
    }
    let mut current_tier = TierLevel::Monthly;

    while attempts < max_attempts {
        attempts += 1;
        let attempt_started = Instant::now();
        let lease = state
            .pool
            .acquire(AcquireSpec {
                route: &route,
                affinity_key: &affinity_key,
                exclude_accounts: &exclude_accounts,
                exclude_providers: &exclude_providers,
                ignore_binding: rebalance,
                est_tokens,
                force_account: forced_account.as_deref(),
                force_provider: forced_provider.as_deref(),
                start_tier: Some(current_tier),
                allowed_accounts: allowed_accounts.as_ref(),
            })
            .await;
        let Some(mut lease) = lease else {
            break;
        };
        let lease_tier = lease.tier;
        if let Some(t) = lease_tier {
            if t > current_tier {
                current_tier = t;
            }
        }
        if let Some(acc) = forced_account.as_deref() {
            lease.decision = format!("override=account:{acc};{}", lease.decision);
        } else if let Some(fp) = forced_provider.as_deref() {
            lease.decision = format!("override=provider:{fp};{}", lease.decision);
        }
        last_decision = lease.decision.clone();
        let Some(provider) = state.cfg.providers.get(&lease.provider).cloned() else {
            push_attempt(
                &mut attempt_trace,
                &lease.account,
                &lease.provider,
                &lease.target.upstream_model,
                0,
                "供应商配置缺失",
                attempt_started.elapsed().as_millis() as i64,
            );
            state.pool.release(&lease, Some(0.0));
            exclude_accounts.insert(lease.account.clone());
            continue;
        };
        let Some(account) = provider
            .accounts
            .iter()
            .find(|a| a.name == lease.account)
            .cloned()
        else {
            push_attempt(
                &mut attempt_trace,
                &lease.account,
                &provider.name,
                &lease.target.upstream_model,
                0,
                "账号配置缺失",
                attempt_started.elapsed().as_millis() as i64,
            );
            state.pool.release(&lease, Some(0.0));
            exclude_accounts.insert(lease.account.clone());
            continue;
        };
        let policy = network::effective_proxy_policy(&provider, &account);
        let mut path = match state.network.ensure_path(&provider.base_url, policy).await {
            Ok(p) if p.decision.kind != "unavailable" => p,
            Ok(p) => {
                last_error = format!("{} 网络不可用: {}", provider.name, p.decision.reason);
                push_attempt(
                    &mut attempt_trace,
                    &lease.account,
                    &provider.name,
                    &lease.target.upstream_model,
                    0,
                    &last_error,
                    attempt_started.elapsed().as_millis() as i64,
                );
                state.pool.release(&lease, Some(0.0));
                exclude_accounts.insert(lease.account.clone());
                continue;
            }
            Err(e) => {
                last_error = format!("{} 网络路径选择失败: {e}", provider.name);
                push_attempt(
                    &mut attempt_trace,
                    &lease.account,
                    &provider.name,
                    &lease.target.upstream_model,
                    0,
                    &last_error,
                    attempt_started.elapsed().as_millis() as i64,
                );
                state.pool.release(&lease, Some(0.0));
                exclude_accounts.insert(lease.account.clone());
                continue;
            }
        };

        // 构造上游请求体
        let body_bytes: Vec<u8> = match provider.wire {
            Wire::Chat => match translate::responses_to_chat(&payload, &lease.target.upstream_model, &provider) {
                Ok(chat) => chat.to_string().into_bytes(),
                Err(e) => {
                    let msg = e.0;
                    // 翻译失败按一次失败尝试处理：记录并继续故障转移（后续 Responses 候选可直通成功）
                    push_attempt(
                        &mut attempt_trace,
                        &lease.account,
                        &provider.name,
                        &lease.target.upstream_model,
                        400,
                        &msg,
                        attempt_started.elapsed().as_millis() as i64,
                    );
                    last_error = format!("400 {msg}");
                    translate_error = Some(msg);
                    state.pool.release(&lease, Some(0.0));
                    exclude_accounts.insert(lease.account.clone());
                    continue;
                }
            },
            Wire::Responses => {
                // 池内 Responses 请求统一重新序列化：去掉 Codex 携带的 stream_options
                // （OpenCode Go 等 portable routing 拒绝该字段），并去掉 previous_response_id
                // （池内可能切换账号/供应商，跨上游响应 ID 无意义，客户端应携带完整 input）。
                // Codex 按内置 openai 发的私有字段（access_programs、output.encrypted_content、
                // configuration_update 等，见 CC Switch #9042）第三方网关也会整条 400，按
                // codex-rs 的 !is_openai 分支一并剥掉；官方转发不经过这里，保持原样。
                let mut body = payload.clone();
                strip_codex_openai_only_request_fields(&mut body);
                if let Some(obj) = body.as_object_mut() {
                    obj.remove("stream_options");
                    obj.remove("previous_response_id");
                    // Anthropic stop_sequences 仅由 Chat 翻译消费；Responses API 不支持该字段。
                    obj.remove("stop_sequences");
                    obj.insert(
                        "model".into(),
                        Value::String(lease.target.upstream_model.clone()),
                    );
                }
                // 思考强度联动供应商声明的上游原生档位（未声明时保持原值透传）。
                translate::apply_provider_reasoning_effort(&mut body, &provider);
                body.to_string().into_bytes()
            }
        };

        let body_bytes = Bytes::from(body_bytes);
        let mut retried_path = false;
        let mut final_resp: Option<reqwest::Response> = None;
        let mut final_err: Option<String> = None;
        loop {
            match upstream::post(
                &path,
                &provider,
                &account,
                body_bytes.clone(),
                &inbound,
                &session_id,
                stream,
            )
            .await
            {
                Ok(r) => {
                    let status = r.status().as_u16();
                    if !retried_path && path_failure_status(status) {
                        if let Some(alt) = state
                            .network
                            .handle_path_failure(&provider.base_url, &path, policy)
                            .await
                        {
                            if alt.decision.label() != path.decision.label() {
                                retried_path = true;
                                path = alt;
                                continue;
                            }
                        }
                    }
                    // 业务响应（4xx/非路径类错误）说明该网络路径可用；路径类状态不污染供应商记忆。
                    if !path_failure_status(status) {
                        state.network.note_success(&provider.base_url, &path, policy);
                    }
                    final_resp = Some(r);
                    break;
                }
                Err(err) => {
                    final_err = Some(err);
                    if !retried_path {
                        if let Some(alt) = state
                            .network
                            .handle_path_failure(&provider.base_url, &path, policy)
                            .await
                        {
                            if alt.decision.label() != path.decision.label() {
                                retried_path = true;
                                path = alt;
                                continue;
                            }
                        }
                    }
                    break;
                }
            }
        }
        let resp = match final_resp {
            Some(r) => r,
            None => {
                let err = final_err.unwrap_or_else(|| "上游连接失败".into());
                last_error = format!("{err}（路径 {}）", path.decision.label());
                push_attempt(
                    &mut attempt_trace,
                    &lease.account,
                    &provider.name,
                    &lease.target.upstream_model,
                    502,
                    &last_error,
                    attempt_started.elapsed().as_millis() as i64,
                );
                // 路径失败不计入账号额度/健康惩罚，只在本请求内排除该账号。
                state.pool.release(&lease, Some(0.0));
                exclude_accounts.insert(lease.account.clone());
                continue;
            }
        };
        let status_code = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();
        let retry_after = upstream::retry_after_seconds(resp.headers());

        if status_code >= 400 {
            let err_body = upstream::read_limited_text(resp, 65536).await;
            let report = state
                .pool
                .report_error_detailed(&lease.account, status_code as u16, retry_after, &err_body);
            let reason = report.reason.clone();
            if status_code == 429
                || matches!(report.kind, ErrorKind::QuotaExhausted | ErrorKind::BillingInsufficient)
            {
                let _ = crate::quota_live::refresh_if_stale_bg(
                    Arc::clone(&state.cfg),
                    Arc::clone(&state.pool),
                    Arc::clone(&state.network),
                    Some(Arc::clone(&state.store)),
                    vec![lease.account.clone()],
                    true,
                );
            }
            if state.cfg.pool.strategy == "tiered" {
                if let Some(win) = report.window {
                    if win > current_tier {
                        current_tier = win;
                    }
                }
            }
            push_attempt(
                &mut attempt_trace,
                &lease.account,
                &provider.name,
                &lease.target.upstream_model,
                status_code as u16,
                &reason,
                attempt_started.elapsed().as_millis() as i64,
            );
            state.pool.release(&lease, Some(0.0));
            last_error = format!("{status_code} {reason}");
            let should_retry = state.cfg.pool.retry_status.contains(&(status_code as u16))
                || state.cfg.pool.disable_status.contains(&(status_code as u16));
            if should_retry && attempts < max_attempts {
                exclude_accounts.insert(lease.account.clone());
                continue;
            }
            state.record_log(&RequestLog {
                route: alias.clone(),
                client_protocol: protocol.as_str().into(),
                aggregation: aggregation.map(|s| s.to_string()).unwrap_or_else(|| "all".to_string()),
                agent: agent.clone(),
                app: app.clone(),
                provider: provider.name.clone(),
                account: lease.account.clone(),
                upstream_model: lease.target.upstream_model.clone(),
                affinity_key: affinity_key.clone(),
                status: status_code as i64,
                upstream_status: Some(status_code as i64),
                stream,
                first_token_ms: None,
                duration_ms: started.elapsed().as_millis() as i64,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_create_tokens: 0,
                reasoning_tokens: 0,
                usage_estimated: false,
                weighted_units: 0.0,
                new_input_tokens: 0,
                cost: 0.0,
                retries: (attempts.saturating_sub(1)) as i64,
                compact: is_compact,
                subagent,
                path: path.decision.label(),
                error: reason,
                attempts: attempt_trace.clone(),
                decision: lease.decision.clone(),
            });
            return passthrough_error(protocol, status_code, &err_body);
        }

        // ---- 成功 ----
        push_attempt(
            &mut attempt_trace,
            &lease.account,
            &provider.name,
            &lease.target.upstream_model,
            200,
            "",
            attempt_started.elapsed().as_millis() as i64,
        );
        if !affinity_key.is_empty() {
            state
                .store
                .touch_binding(&affinity_key, &provider.name, &lease.account, &alias);
            if is_compact {
                state.store.mark_rebalance(
                    &affinity_key,
                    &provider.name,
                    &lease.account,
                    &alias,
                    state.cfg.affinity.compact.pending_ttl_seconds,
                );
            }
        }
        state.pool.report_success(&lease.account);

        if stream {
            // Chat 上游无视 stream=true 时退回非流式 JSON
            if provider.wire == Wire::Chat && !content_type.contains("text/event-stream") {
                match upstream::read_limited_text(resp, 32 * 1024 * 1024).await {
                    text => {
                        let raw = text.into_bytes();
                        let (body, usage) = match serde_json::from_slice::<Value>(&raw) {
                            Ok(chat) => {
                                let usage = TokenUsage::from_chat_usage(chat.get("usage").unwrap_or(&Value::Null));
                                let mut resp_json = translate::chat_to_responses(&chat, &alias);
                                if compaction_request && protocol == Protocol::Responses {
                                    let _ = translate::rewrap_compaction_response(&mut resp_json);
                                }
                                let out = match protocol {
                                    Protocol::Anthropic => translate::responses_to_anthropic(&resp_json, &alias),
                                    Protocol::Chat => translate::responses_to_chat_response(&resp_json, &alias),
                                    _ => resp_json,
                                };
                                (out.to_string().into_bytes(), usage)
                            }
                            Err(_) => {
                                let fallback = TokenUsage::estimate(in_chars, raw.len());
                                (raw.clone(), fallback)
                            }
                        };
                        let weighted = usage_weight(&state.cfg, &account, &provider, &alias, &lease.target.upstream_model, &usage);
        let cost = usage_cost(&state.cfg, &provider, &alias, &lease.target.upstream_model, &usage);
        let new_input = new_input_tokens(&provider, &usage);
                        state.pool.release(&lease, Some(usage.total_tokens() as f64));
                        state.record_log(&RequestLog {
                            route: alias.clone(),
                            client_protocol: protocol.as_str().into(),
                            aggregation: aggregation.map(|s| s.to_string()).unwrap_or_else(|| "all".to_string()),
                            agent: agent.clone(),
                            app: app.clone(),
                            provider: provider.name.clone(),
                            account: lease.account.clone(),
                            upstream_model: lease.target.upstream_model.clone(),
                            affinity_key: affinity_key.clone(),
                            status: 200,
                            upstream_status: Some(status_code as i64),
                            stream: true,
                            first_token_ms: None,
                            duration_ms: started.elapsed().as_millis() as i64,
                            input_tokens: usage.input_tokens as i64,
                            output_tokens: usage.output_tokens as i64,
                            cache_read_tokens: usage.cache_read_tokens as i64,
                            cache_create_tokens: usage.cache_create_tokens as i64,
                            reasoning_tokens: usage.reasoning_tokens as i64,
                            usage_estimated: usage.estimated,
                            weighted_units: weighted,
                            new_input_tokens: new_input,
                            cost,
                            retries: (attempts.saturating_sub(1)) as i64,
                            compact: is_compact,
                            subagent,
                            path: path.decision.label(),
                            error: String::new(),
                            attempts: attempt_trace.clone(),
                            decision: lease.decision.clone(),
                        });
                        let mut response = Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                            .body(Body::from(body))
                            .unwrap();
                        add_pool_headers(
                            &mut response,
                            &provider.name,
                            &lease.account,
                            &path.decision.label(),
                            &lease.decision,
                        );
                        return response;
                    }
                }
            }
            let stream_base_url = provider.base_url.clone();
            return stream_to_client(
                state,
                resp,
                provider,
                account,
                lease,
                alias,
                protocol,
                agent,
                app.clone(),
                affinity_key,
                is_compact,
                subagent,
                started,
                attempts,
                attempt_trace.clone(),
                in_chars,
                aggregation.map(|s| s.to_string()).unwrap_or_else(|| "all".to_string()),
                path.decision.label(),
                stream_base_url,
                policy,
                path.decision.kind == "proxy",
                sequential_reasoning && !compaction_request,
                compaction_request,
                guard,
                content_type,
            )
            .await;
        }

        // ---- 非流式 ----
        let raw = match read_body_bytes(resp, 32 * 1024 * 1024).await {
            Ok(b) => b,
            Err(e) => {
                state.pool.release(&lease, Some(0.0));
                return api_error(protocol, 502, format!("读取上游响应失败: {e}"), "upstream_error", "upstream_read_failed", &[]);
            }
        };
        let mut out_body: Vec<u8> = raw.clone();
        let mut usage: TokenUsage;
        let mut output_status = status_code;
        if provider.wire == Wire::Chat {
            match serde_json::from_slice::<Value>(&raw) {
                Ok(chat) => {
                    usage = TokenUsage::from_chat_usage(chat.get("usage").unwrap_or(&Value::Null));
                    let mut resp_json = translate::chat_to_responses(&chat, &alias);
                    if compaction_request && protocol == Protocol::Responses {
                        let _ = translate::rewrap_compaction_response(&mut resp_json);
                    }
                    let out = match protocol {
                        Protocol::Anthropic => translate::responses_to_anthropic(&resp_json, &alias),
                        Protocol::Chat => translate::responses_to_chat_response(&resp_json, &alias),
                        _ => resp_json,
                    };
                    out_body = out.to_string().into_bytes();
                    output_status = 200;
                }
                Err(_) => {
                    usage = TokenUsage::estimate(in_chars, raw.len());
                    if protocol == Protocol::Anthropic {
                        let msg = format!("上游返回非 JSON（HTTP {status_code}）");
                        state.pool.release(&lease, Some(0.0));
                        return api_error(protocol, status_code, msg, "upstream_error", "upstream_invalid_json", &[]);
                    }
                }
            }
        } else if protocol == Protocol::Anthropic || protocol == Protocol::Chat {
            match serde_json::from_slice::<Value>(&raw) {
                Ok(resp_json) => {
                    usage = TokenUsage::from_responses_usage(resp_json.get("usage").unwrap_or(&Value::Null));
                    let out = if protocol == Protocol::Anthropic {
                        translate::responses_to_anthropic(&resp_json, &alias)
                    } else {
                        translate::responses_to_chat_response(&resp_json, &alias)
                    };
                    out_body = out.to_string().into_bytes();
                    output_status = 200;
                }
                Err(_) => {
                    state.pool.release(&lease, Some(0.0));
                    return api_error(protocol, status_code, "上游返回非 JSON", "upstream_error", "upstream_invalid_json", &[]);
                }
            }
        } else if compaction_request && protocol == Protocol::Responses {
            match serde_json::from_slice::<Value>(&raw) {
                Ok(mut resp_json) => {
                    usage = TokenUsage::from_responses_usage(resp_json.get("usage").unwrap_or(&Value::Null));
                    if translate::rewrap_compaction_response(&mut resp_json) {
                        out_body = resp_json.to_string().into_bytes();
                    }
                }
                Err(_) => {
                    usage = TokenUsage::estimate(in_chars, raw.len());
                }
            }
        } else {
            usage = usage_from_responses_json(&raw).unwrap_or_else(|| TokenUsage::estimate(in_chars, raw.len()));
        }
        if usage.total_tokens() == 0 {
            usage = TokenUsage::estimate(in_chars, out_body.len());
        }
        let weighted = usage_weight(&state.cfg, &account, &provider, &alias, &lease.target.upstream_model, &usage);
        let cost = usage_cost(&state.cfg, &provider, &alias, &lease.target.upstream_model, &usage);
        let new_input = new_input_tokens(&provider, &usage);
        state.pool.release(&lease, Some(usage.total_tokens() as f64));
        state.record_log(&RequestLog {
            route: alias.clone(),
            client_protocol: protocol.as_str().into(),
            aggregation: aggregation.map(|s| s.to_string()).unwrap_or_else(|| "all".to_string()),
            agent: agent.clone(),
            app: app.clone(),
            provider: provider.name.clone(),
            account: lease.account.clone(),
            upstream_model: lease.target.upstream_model.clone(),
            affinity_key: affinity_key.clone(),
            status: output_status as i64,
            upstream_status: Some(status_code as i64),
            stream: false,
            first_token_ms: None,
            duration_ms: started.elapsed().as_millis() as i64,
            input_tokens: usage.input_tokens as i64,
            output_tokens: usage.output_tokens as i64,
            cache_read_tokens: usage.cache_read_tokens as i64,
            cache_create_tokens: usage.cache_create_tokens as i64,
            reasoning_tokens: usage.reasoning_tokens as i64,
            usage_estimated: usage.estimated,
            weighted_units: weighted,
            new_input_tokens: new_input,
            cost,
            retries: (attempts.saturating_sub(1)) as i64,
            compact: is_compact,
            subagent,
            path: path.decision.label(),
            error: String::new(),
            attempts: attempt_trace.clone(),
            decision: lease.decision.clone(),
        });
        drop(guard);
        let mut response = Response::builder()
            .status(StatusCode::from_u16(output_status).unwrap_or(StatusCode::OK))
            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
            .body(Body::from(out_body))
            .unwrap();
        add_pool_headers(
            &mut response,
            &provider.name,
            &lease.account,
            &path.decision.label(),
            &lease.decision,
        );
        return response;
    }

    // 翻译失败且已无更多尝试：返回 400（保留最后一次尝试链）
    if let Some(msg) = translate_error {
        state.record_log(&RequestLog {
            route: alias.clone(),
            client_protocol: protocol.as_str().into(),
            aggregation: aggregation.map(|s| s.to_string()).unwrap_or_else(|| "all".to_string()),
            agent: agent.clone(),
            app: app.clone(),
            provider: String::new(),
            account: String::new(),
            upstream_model: String::new(),
            affinity_key: affinity_key.clone(),
            status: 400,
            upstream_status: None,
            stream,
            first_token_ms: None,
            duration_ms: started.elapsed().as_millis() as i64,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_create_tokens: 0,
            reasoning_tokens: 0,
            usage_estimated: false,
            weighted_units: 0.0,
            new_input_tokens: 0,
            cost: 0.0,
            retries: attempts.saturating_sub(1) as i64,
            compact: is_compact,
            subagent,
            path: String::new(),
            error: msg.clone(),
            attempts: attempt_trace.clone(),
            decision: last_decision.clone(),
        });
        drop(guard);
        return api_error(
            protocol,
            400,
            msg,
            "invalid_request_error",
            "unsupported_for_provider",
            &[],
        );
    }

    // ---- 无可用账号 ----
    let _ = &exclude_providers;
    let detail = state.pool.unavailable_detail(
        &route,
        &exclude_accounts,
        &exclude_providers,
        allowed_accounts.as_ref(),
        &last_error,
    );
    let message = format!("模型 {alias} 当前没有可用账号；{detail}");
    state.record_log(&RequestLog {
        route: alias.clone(),
        client_protocol: protocol.as_str().into(),
        aggregation: aggregation.map(|s| s.to_string()).unwrap_or_else(|| "all".to_string()),
        agent,
        app: app.clone(),
        provider: String::new(),
        account: String::new(),
        upstream_model: String::new(),
        affinity_key,
        status: 503,
        upstream_status: None,
        stream,
        first_token_ms: None,
        duration_ms: started.elapsed().as_millis() as i64,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_create_tokens: 0,
        reasoning_tokens: 0,
        usage_estimated: false,
        weighted_units: 0.0,
        new_input_tokens: 0,
        cost: 0.0,
        retries: attempts as i64,
        compact: is_compact,
        subagent,
        path: String::new(),
        error: message.clone(),
        attempts: attempt_trace.clone(),
        decision: last_decision.clone(),
    });
    drop(guard);
    api_error(
        protocol,
        503,
        message,
        "pool_unavailable",
        "no_account_available",
        &[("Retry-After", "5")],
    )
}

impl AppState {
    fn record_log(&self, r: &RequestLog) {
        let _ = self.store.record_request(r);
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in bytes {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn push_attempt(
    trace: &mut Vec<Value>,
    account: &str,
    provider: &str,
    model: &str,
    status: u16,
    error: &str,
    duration_ms: i64,
) {
    trace.push(json!({
        "account": account,
        "provider": provider,
        "upstream_model": model,
        "status": status,
        "error": error.chars().take(240).collect::<String>(),
        "duration_ms": duration_ms,
    }));
}

fn add_pool_headers(
    response: &mut Response,
    provider: &str,
    account: &str,
    path: &str,
    decision: &str,
) {
    let headers = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(provider) {
        headers.insert("x-tierbend-provider", v);
    }
    if let Ok(v) = HeaderValue::from_str(account) {
        headers.insert("x-tierbend-account", v);
    }
    if let Ok(v) = HeaderValue::from_str(path) {
        headers.insert("x-tierbend-path", v);
    }
    if let Ok(v) = HeaderValue::from_str(decision) {
        headers.insert("x-tierbend-reason", v);
    }
}

fn passthrough_error(protocol: Protocol, status: u16, body_text: &str) -> Response {
    if protocol == Protocol::Anthropic {
        let value: Option<Value> = serde_json::from_str(body_text).ok();
        let message = value
            .as_ref()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message").and_then(|m| m.as_str()))
                    .or_else(|| v.get("error").and_then(|e| e.as_str()))
                    .or_else(|| v.get("message").and_then(|m| m.as_str()))
            })
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if body_text.trim().is_empty() {
                    format!("上游返回 {status}")
                } else {
                    body_text.chars().take(500).collect()
                }
            });
        return api_error(
            protocol,
            status,
            message,
            if status >= 500 { "api_error" } else { "invalid_request_error" },
            "upstream_error",
            &[],
        );
    }
    match serde_json::from_str::<Value>(body_text) {
        Ok(v) => {
            let mut resp = Response::builder()
                .status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap();
            // 保留原 JSON 结构
            resp.headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            resp
        }
        Err(_) => api_error(
            protocol,
            status,
            if body_text.trim().is_empty() {
                format!("上游返回 {status}")
            } else {
                body_text.chars().take(500).collect()
            },
            "upstream_error",
            "",
            &[],
        ),
    }
}

fn codex_official_base() -> String {
    std::env::var("TIERBEND_CODEX_OFFICIAL_BASE")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://chatgpt.com/backend-api/codex".to_string())
}

fn strip_sequential_reasoning_stream_option(body: Vec<u8>) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(obj) = value.as_object_mut() else {
        return body;
    };
    let mut changed = false;
    let mut remove_stream_options = false;
    if let Some(so) = obj
        .get_mut("stream_options")
        .and_then(Value::as_object_mut)
    {
        if so
            .get("reasoning_summary_delivery")
            .and_then(Value::as_str)
            == Some("sequential_cutoff")
        {
            so.remove("reasoning_summary_delivery");
            changed = true;
        }
        remove_stream_options = so.is_empty();
    }
    if remove_stream_options {
        obj.remove("stream_options");
    }
    if changed {
        serde_json::to_vec(&value).unwrap_or(body)
    } else {
        body
    }
}

/// Codex 对内置 openai 才发的 `encrypted_content` 条目类型：codex-rs
/// `ResponseItem::clear_encrypted_content` 覆盖的类型（reasoning / compaction 保留）。
const CODEX_OPENAI_ONLY_ENCRYPTED_CONTENT_ITEM_TYPES: &[&str] = &[
    "message",
    "local_shell_call",
    "function_call",
    "tool_search_call",
    "custom_tool_call",
    "web_search_call",
    "image_generation_call",
];

/// 去除 Codex 以为在跟 ChatGPT 后端说话时才携带的私有字段（与 CC Switch #9042 /
/// codex-rs `build_responses_request` 的 `!is_openai` 分支一致）：`include` 里的
/// `output.encrypted_content`、`stream_options.reasoning_summary_delivery`、顶层
/// `access_programs`、`input` 里的 `configuration_update` 条目 / 条目级
/// `internal_chat_message_metadata_passthrough`、非 reasoning/compaction 条目的
/// `encrypted_content`、`function_call.encrypted_function_args`。第三方原生 Responses
/// 网关（OpenCode Go 等）收到这些字段会整条 400（实测 `access_programs: requires a
/// native Responses target`）。官方转发不调用本函数。返回是否改写。
fn strip_codex_openai_only_request_fields(body: &mut Value) -> bool {
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    let mut include_gone = false;
    let include_changed = match obj.get_mut("include").and_then(Value::as_array_mut) {
        Some(include) => {
            let before = include.len();
            include.retain(|marker| marker.as_str() != Some("output.encrypted_content"));
            let changed_here = include.len() != before;
            include_gone = changed_here && include.is_empty();
            changed_here
        }
        None => false,
    };
    changed |= include_changed;
    if include_gone {
        obj.remove("include");
    }
    let mut stream_options_gone = false;
    if let Some(so) = obj
        .get_mut("stream_options")
        .and_then(Value::as_object_mut)
    {
        if so.remove("reasoning_summary_delivery").is_some() {
            changed = true;
            stream_options_gone = so.is_empty();
        }
    }
    if stream_options_gone {
        obj.remove("stream_options");
    }
    changed |= obj.remove("access_programs").is_some();
    if let Some(input) = obj.get_mut("input").and_then(Value::as_array_mut) {
        let before = input.len();
        input.retain(|item| {
            item.get("type").and_then(Value::as_str) != Some("configuration_update")
        });
        changed |= input.len() != before;
        for item in input.iter_mut() {
            let Some(item_obj) = item.as_object_mut() else {
                continue;
            };
            changed |= item_obj
                .remove("internal_chat_message_metadata_passthrough")
                .is_some();
            let item_type = item_obj.get("type").and_then(Value::as_str);
            let drops_encrypted_content = item_type
                .is_some_and(|t| CODEX_OPENAI_ONLY_ENCRYPTED_CONTENT_ITEM_TYPES.contains(&t));
            let is_function_call = item_type == Some("function_call");
            if drops_encrypted_content {
                changed |= item_obj.remove("encrypted_content").is_some();
            }
            if is_function_call {
                changed |= item_obj.remove("encrypted_function_args").is_some();
            }
        }
    }
    changed
}

fn official_forward_header(name: &str) -> bool {
    !matches!(
        name,
        "host"
            | "content-length"
            | "connection"
            | "keep-alive"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "accept-encoding"
            | "content-encoding"
    )
}

/// 网络路径级 HTTP 状态（代理拒绝、网关/中转故障）：可触发路径确认并尝试备用路径重试。
fn path_failure_status(status: u16) -> bool {
    matches!(status, 407 | 502 | 503 | 504)
}

async fn official_path(
    state: &AppState,
    base: &str,
) -> Result<crate::network::ResolvedPath, String> {
    let path = state
        .network
        .ensure_proxy_preferred_path(base)
        .await
        .map_err(|e| format!("官方上游网络选择失败: {e}"))?;
    if path.decision.kind == "unavailable" {
        return Err(format!("官方上游网络不可用: {}", path.decision.reason));
    }
    Ok(path)
}

/// 官方转发遇到这些上游状态说明当前网络路径可能失效（代理拒绝/墙内拦截/网关故障），
/// 会触发一次代理确认并尝试备用路径重试；普通 400/401/429 等业务错误不触发。
fn official_path_failure_status(status: u16) -> bool {
    matches!(status, 403 | 407 | 502 | 503 | 504)
}

pub(crate) const OFFICIAL_PROVIDER: &str = "codex-official";
pub(crate) const CLAUDE_OFFICIAL_PROVIDER: &str = "claude-official";

/// 官方直通 provider（Codex / Claude）；统计与分析按官方流量单独归类。
pub(crate) fn is_official_provider(k: &str) -> bool {
    k == OFFICIAL_PROVIDER || k == CLAUDE_OFFICIAL_PROVIDER
}

/// 官方转发请求的日志上下文：官方流量同样保留到请求日志，但标记为 codex-official、
/// 账号留空、weighted_units/cost 为 0，不进入池内调度/额度统计。
#[derive(Clone)]
struct OfficialLogMeta {
    state: AppState,
    route: String,
    aggregation: String,
    agent: String,
    app: String,
    protocol: Protocol,
    stream: bool,
    compact: bool,
    subagent: bool,
    input_chars: usize,
    started: Instant,
}

fn official_log_meta(
    state: &AppState,
    headers: &HeaderMap,
    payload: &Value,
    model: &str,
    scope: Option<&str>,
    protocol: Protocol,
    compact: bool,
    started: Instant,
) -> OfficialLogMeta {
    let inbound = headers_to_map(headers);
    let agent = inbound
        .get("x-pool-agent")
        .cloned()
        .or_else(|| {
            payload
                .get("metadata")
                .and_then(|m| m.get("agent"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let app = infer_app(&inbound, payload, protocol);
    let subagent = detect_subagent_request(&inbound, payload);
    OfficialLogMeta {
        state: state.clone(),
        route: model.to_string(),
        aggregation: scope.map(str::to_string).unwrap_or_else(|| "all".to_string()),
        agent,
        app,
        protocol,
        stream: payload.get("stream").and_then(Value::as_bool).unwrap_or(false),
        compact,
        subagent,
        input_chars: input_chars(payload),
        started,
    }
}

/// 官方 ChatGPT Codex 后端的 SSE 响应实测不带 `Content-Type`（200 + chunked，
/// 响应头只有 x-codex-* / Transfer-Encoding 等）。JSON 响应才带 application/json。
/// 因此只在明确 JSON/HTML 时按非 SSE 处理；请求要求 stream 且没有冲突类型时按 SSE 处理。
fn upstream_is_sse(content_type: &str, stream_requested: bool) -> bool {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("text/event-stream") || ct.contains("text/plain") {
        return true;
    }
    if ct.contains("application/json") || ct.contains("text/html") {
        return false;
    }
    stream_requested
}

fn official_error_summary(_status: u16, raw: &[u8]) -> String {
    if let Ok(v) = serde_json::from_slice::<Value>(raw) {
        if let Some(msg) = v
            .pointer("/error/message")
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
        {
            return msg.chars().take(300).collect();
        }
    }
    let text = String::from_utf8_lossy(raw);
    text.trim().chars().take(300).collect()
}

fn record_official_log(
    meta: &OfficialLogMeta,
    provider: &str,
    status: i64,
    upstream_status: Option<i64>,
    first_token_ms: Option<i64>,
    duration_ms: i64,
    usage: &TokenUsage,
    error: &str,
    network_label: &str,
) {
    let new_input = usage
        .input_tokens
        .saturating_sub(usage.cache_read_tokens.saturating_add(usage.cache_create_tokens))
        as i64;
    let attempts = vec![json!({
        "account": "",
        "provider": provider,
        "upstream_model": meta.route,
        "status": status,
        "duration_ms": duration_ms,
        "error": error,
    })];
    meta.state.record_log(&RequestLog {
        route: meta.route.clone(),
        client_protocol: meta.protocol.as_str().into(),
        aggregation: meta.aggregation.clone(),
        agent: meta.agent.clone(),
        app: meta.app.clone(),
        provider: provider.to_string(),
        account: String::new(),
        upstream_model: meta.route.clone(),
        affinity_key: String::new(),
        status,
        upstream_status,
        stream: meta.stream,
        first_token_ms,
        duration_ms,
        input_tokens: usage.input_tokens as i64,
        output_tokens: usage.output_tokens as i64,
        cache_read_tokens: usage.cache_read_tokens as i64,
        cache_create_tokens: usage.cache_create_tokens as i64,
        reasoning_tokens: usage.reasoning_tokens as i64,
        usage_estimated: usage.estimated,
        weighted_units: 0.0,
        new_input_tokens: new_input,
        cost: 0.0,
        retries: 0,
        compact: meta.compact,
        subagent: meta.subagent,
        path: "official".into(),
        error: error.to_string(),
        attempts,
        decision: format!("official;network={network_label}"),
    });
}

#[allow(clippy::too_many_arguments)]
async fn proxy_official_response(
    resp: reqwest::Response,
    guard: Option<AdmissionGuard>,
    idle_secs: u64,
    network: Arc<NetworkManager>,
    base: String,
    path_was_proxy: bool,
    sequential_reasoning: bool,
    stream_requested: bool,
    meta: OfficialLogMeta,
) -> Response {
    let upstream_ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let is_sse = status.is_success() && upstream_is_sse(&upstream_ct, stream_requested);
    let rewrite_sequential = sequential_reasoning && is_sse;
    let status_code = status.as_u16();
    let mut builder = Response::builder().status(status);
    for (name, value) in resp.headers().iter() {
        let n = name.as_str();
        if is_sse && n.eq_ignore_ascii_case("content-type") {
            continue;
        }
        if matches!(
            n,
            "content-length"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "upgrade"
        ) {
            continue;
        }
        if let Ok(hv) = HeaderValue::from_bytes(value.as_bytes()) {
            builder = builder.header(n, hv);
        }
    }
    // 官方上游 SSE 不带 Content-Type；统一补成标准 SSE 类型，HTTP 客户端与 WS 桥都能识别。
    if is_sse {
        builder = builder.header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8");
    }
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    tokio::spawn(async move {
        let _guard = guard;
        let mut upstream = resp.bytes_stream();
        // 官方上游若不实现 sequential_cutoff（只发 reasoning_summary_text.delta），
        // 转发层同样改写成逐段 done，避免 Codex 在该模式下忽略 delta 导致官方模型思考不显示。
        let mut bridge = if rewrite_sequential {
            Some(SequentialReasoningStream::default())
        } else {
            None
        };
        let mut usage_tap = UsageTap::default();
        let mut first_token_ms: Option<i64> = None;
        let mut response_bytes = 0usize;
        let mut head_buf: Vec<u8> = Vec::new();
        let mut stream_error = String::new();
        loop {
            match tokio::time::timeout(
                Duration::from_secs(idle_secs.max(1)),
                upstream.next(),
            )
            .await
            {
                Ok(Some(Ok(bytes))) => {
                    if is_sse && first_token_ms.is_none() {
                        first_token_ms = Some(meta.started.elapsed().as_millis() as i64);
                    }
                    response_bytes += bytes.len();
                    if is_sse {
                        usage_tap.feed(&bytes);
                    } else if head_buf.len() < 256 * 1024 {
                        let take = (256 * 1024 - head_buf.len()).min(bytes.len());
                        head_buf.extend_from_slice(&bytes[..take]);
                    }
                    let out: Vec<u8> = if let Some(bridge) = bridge.as_mut() {
                        bridge.feed(&bytes)
                    } else {
                        bytes.to_vec()
                    };
                    if !out.is_empty() && tx.send(Ok(Bytes::from(out))).await.is_err() {
                        stream_error = "客户端断开".into();
                        break;
                    }
                }
                Ok(Some(Err(e))) => {
                    stream_error = format!("上游读取失败: {e}");
                    let net = Arc::clone(&network);
                    let base = base.clone();
                    tokio::spawn(async move {
                        net.notify_stream_failure(&base, path_was_proxy, ProxyPolicy::Proxy)
                            .await;
                    });
                    let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                    break;
                }
                Ok(None) => {
                    if let Some(bridge) = bridge.as_mut() {
                        let tail = bridge.finish();
                        if !tail.is_empty() {
                            let _ = tx.send(Ok(Bytes::from(tail))).await;
                        }
                    }
                    break;
                }
                Err(_) => {
                    stream_error = format!("上游流空闲超时（{}s）", idle_secs.max(1));
                    let net = Arc::clone(&network);
                    let base = base.clone();
                    tokio::spawn(async move {
                        net.notify_stream_failure(&base, path_was_proxy, ProxyPolicy::Proxy)
                            .await;
                    });
                    break;
                }
            }
        }
        let mut usage = if status_code < 400 {
            usage_tap.usage().unwrap_or_default()
        } else {
            TokenUsage::default()
        };
        if usage.total_tokens() == 0 && status_code < 400 {
            if !is_sse && !head_buf.is_empty() {
                if let Some(u) = usage_from_responses_json(&head_buf) {
                    if u.total_tokens() > 0 {
                        usage = u;
                    }
                }
            }
            if usage.total_tokens() == 0 && response_bytes > 0 {
                usage = usage_tap.fallback_usage(meta.input_chars, response_bytes);
            }
        }
        let error_text = if !stream_error.is_empty() {
            stream_error.clone()
        } else if status_code >= 400 {
            official_error_summary(status_code, &head_buf)
        } else {
            String::new()
        };
        let log_status = if !stream_error.is_empty() && status_code < 400 {
            502
        } else {
            status_code as i64
        };
        let network_label = if path_was_proxy { "proxy" } else { "direct" };
        record_official_log(
            &meta,
            OFFICIAL_PROVIDER,
            log_status,
            Some(status_code as i64),
            first_token_ms,
            meta.started.elapsed().as_millis() as i64,
            &usage,
            &error_text,
            network_label,
        );
    });
    let mut out = builder
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap_or_else(|_| {
            api_error(
                Protocol::Responses,
                502,
                "构造官方上游响应失败",
                "upstream_error",
                "official_proxy_failed",
                &[],
            )
        });
    out.headers_mut()
        .insert("x-tierbend-path", HeaderValue::from_static("official"));
    out
}

/// 官方主模型请求（Responses / compact）原样转发到 ChatGPT Codex 后端，使用 Codex 自带的
/// 官方登录头；池内路由别名不进入这里。错误状态原样交回，由 Codex 自己处理。
async fn forward_codex_official_responses(
    state: AppState,
    uri: &axum::http::Uri,
    headers: HeaderMap,
    body: Vec<u8>,
    guard: AdmissionGuard,
    sequential_reasoning: bool,
    meta: OfficialLogMeta,
) -> Response {
    // Codex 在并发思考摘要特性开启时发送 `stream_options.reasoning_summary_delivery =
    // sequential_cutoff`。官方 ChatGPT Codex 后端收到该选项后会完全不发响应里的
    // reasoning_summary 事件（实测 delta / done 均无），Codex 在 sequential_cutoff 模式又只认
    // done 事件，导致官方模型思考不显示。这里剥离该选项让官方按普通 delta 流式返回，
    // 再由 proxy_official_response 改写为逐段 done。
    let body = if sequential_reasoning {
        strip_sequential_reasoning_stream_option(body)
    } else {
        body
    };
    // Codex 在池内模型上做过上下文压缩后，历史里会回放 Tierbend 生成的 compaction 条目
    // （`encrypted_content` 以 `tierbend-compaction:v1` 开头）；切回官方模型时官方后端会把
    // `cmp_...` 当自己的密文校验并报 400 `could not be verified`。转发前把这类条目还原为
    // 摘要用户消息；官方自己签发/纯官方线程的请求保持不变。
    let body = if let Ok(mut value) = serde_json::from_slice::<Value>(&body) {
        if translate::scrub_tierbend_compaction_for_official(&mut value) {
            value.to_string().into_bytes()
        } else {
            body
        }
    } else {
        body
    };
    let Some(auth) = state.agents.codex_official_auth() else {
        let msg = "缺少 ~/.codex/auth.json 官方登录凭据";
        record_official_log(
            &meta,
            OFFICIAL_PROVIDER,
            401,
            None,
            None,
            meta.started.elapsed().as_millis() as i64,
            &TokenUsage::default(),
            msg,
            "none",
        );
        return api_error(
            Protocol::Responses,
            401,
            msg,
            "authentication_error",
            "official_auth_missing",
            &[],
        );
    };
    let base = codex_official_base();
    let mut path = match official_path(&state, &base).await {
        Ok(p) => p,
        Err(e) => {
            record_official_log(
                &meta,
                OFFICIAL_PROVIDER,
                502,
                None,
                None,
                meta.started.elapsed().as_millis() as i64,
                &TokenUsage::default(),
                &e,
                "unknown",
            );
            return api_error(
                Protocol::Responses,
                502,
                e,
                "upstream_error",
                "official_network_unavailable",
                &[],
            )
        }
    };
    let suffix = if uri.path().ends_with("/compact") {
        "/responses/compact"
    } else {
        "/responses"
    };
    let url = match uri.query() {
        Some(q) if !q.is_empty() => format!("{base}{suffix}?{q}"),
        _ => format!("{base}{suffix}"),
    };
    let body = Bytes::from(body);
    let mut retried_path = false;
    let resp = loop {
        let mut req = path.client.post(&url);
        for (name, value) in headers.iter() {
            if !official_forward_header(name.as_str()) {
                continue;
            }
            if let (Ok(n), Ok(v)) = (
                reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()),
                reqwest::header::HeaderValue::from_bytes(value.as_bytes()),
            ) {
                req = req.header(n, v);
            }
        }
        if !headers.contains_key("chatgpt-account-id") {
            if let Some(account_id) = auth.account_id.as_deref() {
                if let Ok(v) = reqwest::header::HeaderValue::from_str(account_id) {
                    req = req.header("chatgpt-account-id", v);
                }
            }
        }
        match tokio::time::timeout(
            Duration::from_secs(180),
            req.body(body.clone()).send(),
        )
        .await
        {
            Ok(Ok(r)) => {
                let status = r.status().as_u16();
                if !retried_path && official_path_failure_status(status) {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.label() != path.decision.label() {
                            retried_path = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                if !official_path_failure_status(status) {
                    state
                        .network
                        .note_success(&base, &path, ProxyPolicy::Proxy);
                }
                break r;
            }
            Ok(Err(e)) => {
                if !retried_path {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.label() != path.decision.label() {
                            retried_path = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                let msg = format!("官方上游连接失败: {e}");
                record_official_log(
                    &meta,
                    OFFICIAL_PROVIDER,
                    502,
                    None,
                    None,
                    meta.started.elapsed().as_millis() as i64,
                    &TokenUsage::default(),
                    &msg,
                    "unknown",
                );
                return api_error(
                    Protocol::Responses,
                    502,
                    msg,
                    "upstream_error",
                    "official_connect_failed",
                    &[],
                );
            }
            Err(_) => {
                if !retried_path {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.label() != path.decision.label() {
                            retried_path = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                let msg = "官方上游超时";
                record_official_log(
                    &meta,
                    OFFICIAL_PROVIDER,
                    504,
                    None,
                    None,
                    meta.started.elapsed().as_millis() as i64,
                    &TokenUsage::default(),
                    msg,
                    "unknown",
                );
                return api_error(
                    Protocol::Responses,
                    504,
                    msg,
                    "upstream_error",
                    "official_timeout",
                    &[],
                );
            }
        }
    };
    let idle = state.cfg.pool.stream_idle_timeout_seconds;
    let path_was_proxy = path.decision.kind == "proxy";
    let stream_requested = meta.stream;
    proxy_official_response(
        resp,
        Some(guard),
        idle,
        Arc::clone(&state.network),
        base,
        path_was_proxy,
        sequential_reasoning,
        stream_requested,
        meta,
    )
    .await
}

// ================================================================ Claude 官方透明直通

/// Claude 官方上游基址（默认 https://api.anthropic.com，可用 TIERBEND_CLAUDE_OFFICIAL_BASE 覆盖）。
fn claude_official_base() -> String {
    std::env::var("TIERBEND_CLAUDE_OFFICIAL_BASE")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://api.anthropic.com".to_string())
}

/// 官方直通仅允许本机回环监听（127.0.0.1 / localhost / ::1）；避免网关暴露到网络后
/// 被当作免费转发本机 Claude 登录凭据的入口。
fn claude_official_loopback(cfg: &Config) -> bool {
    let host = cfg.server.host.trim().to_ascii_lowercase();
    matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// 跟踪 Anthropic `/v1/messages` SSE 的 usage：`message_start` 里的 message.usage 是输入侧
/// （input/cache 读/写），`message_delta` 只带累计输出与可选缓存读，按增量合并。
#[derive(Default)]
struct AnthropicUsageTap {
    line: Vec<u8>,
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_create_tokens: u64,
    output_tokens: u64,
    saw_usage: bool,
    output_chars: usize,
}

impl AnthropicUsageTap {
    fn feed(&mut self, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        let mut start = 0usize;
        while let Some(pos) = raw[start..].iter().position(|&b| b == b'\n') {
            let end = start + pos;
            self.line.extend_from_slice(&raw[start..end]);
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            self.process_line();
            self.line.clear();
            start = end + 1;
        }
        if start < raw.len() {
            self.line.extend_from_slice(&raw[start..]);
        }
    }

    fn flush_line(&mut self) {
        if self.line.is_empty() {
            return;
        }
        if self.line.last() == Some(&b'\r') {
            self.line.pop();
        }
        self.process_line();
        self.line.clear();
    }

    fn process_line(&mut self) {
        let Ok(text) = std::str::from_utf8(&self.line) else {
            return;
        };
        let Some(rest) = text.strip_prefix("data:") else {
            return;
        };
        let data = rest.trim();
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            return;
        };
        match chunk.get("type").and_then(Value::as_str).unwrap_or("") {
            "message_start" => {
                if let Some(usage) = chunk.pointer("/message/usage") {
                    let u = TokenUsage::from_anthropic_usage(usage);
                    if u.total_tokens() > 0 {
                        self.saw_usage = true;
                    }
                    self.input_tokens = u.input_tokens;
                    self.cache_read_tokens = u.cache_read_tokens;
                    self.cache_create_tokens = u.cache_create_tokens;
                    self.output_tokens = u.output_tokens;
                }
            }
            "message_delta" => {
                if let Some(usage) = chunk.get("usage").filter(|v| v.is_object()) {
                    let u = TokenUsage::from_anthropic_usage(usage);
                    if u.output_tokens > 0 {
                        self.output_tokens = u.output_tokens;
                        self.saw_usage = true;
                    }
                    if u.cache_read_tokens > 0 {
                        self.cache_read_tokens = u.cache_read_tokens;
                        self.saw_usage = true;
                    }
                    if u.cache_create_tokens > 0 {
                        self.cache_create_tokens = u.cache_create_tokens;
                        self.saw_usage = true;
                    }
                }
            }
            "content_block_delta" => {
                if let Some(t) = chunk.pointer("/delta/text").and_then(Value::as_str) {
                    self.output_chars += t.chars().count();
                }
            }
            _ => {}
        }
    }

    fn usage(&mut self) -> Option<TokenUsage> {
        self.flush_line();
        if !self.saw_usage {
            return None;
        }
        Some(TokenUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_create_tokens: self.cache_create_tokens,
            reasoning_tokens: 0,
            estimated: false,
        })
    }

    fn fallback_usage(&self, input_chars: usize, raw_bytes: usize) -> TokenUsage {
        let output_chars = if self.output_chars > 0 {
            self.output_chars
        } else {
            raw_bytes / 8
        };
        TokenUsage::estimate(input_chars, output_chars)
    }
}

/// 从非流 Anthropic JSON 响应里读取 usage。
fn usage_from_anthropic_json(raw: &[u8]) -> Option<TokenUsage> {
    let value: Value = serde_json::from_slice(raw).ok()?;
    let usage = value.get("usage")?;
    if usage.is_null() {
        return None;
    }
    let u = TokenUsage::from_anthropic_usage(usage);
    (u.total_tokens() > 0).then_some(u)
}

/// 判断请求头是否要转发给 Claude 官方上游。
fn claude_official_forward_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if n.starts_with("proxy-") {
        return false;
    }
    !matches!(
        n.as_str(),
        "host"
            | "content-length"
            | "connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "accept-encoding"
            | "authorization"
            | "x-api-key"
    )
}

#[allow(clippy::too_many_arguments)]
async fn proxy_claude_official_response(
    resp: reqwest::Response,
    guard: Option<AdmissionGuard>,
    idle_secs: u64,
    network: Arc<NetworkManager>,
    base: String,
    path_was_proxy: bool,
    stream_requested: bool,
    meta: OfficialLogMeta,
) -> Response {
    let upstream_ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let status_code = status.as_u16();
    let is_sse = status.is_success() && upstream_is_sse(&upstream_ct, stream_requested);
    let mut builder = Response::builder().status(status);
    for (name, value) in resp.headers().iter() {
        let n = name.as_str();
        if is_sse && n.eq_ignore_ascii_case("content-type") {
            continue;
        }
        if matches!(
            n,
            "content-length"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "upgrade"
        ) {
            continue;
        }
        if let Ok(hv) = HeaderValue::from_bytes(value.as_bytes()) {
            builder = builder.header(n, hv);
        }
    }
    if is_sse {
        builder = builder.header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8");
    }
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    tokio::spawn(async move {
        let _guard = guard;
        let mut upstream = resp.bytes_stream();
        let mut usage_tap = AnthropicUsageTap::default();
        let mut first_token_ms: Option<i64> = None;
        let mut response_bytes = 0usize;
        let mut head_buf: Vec<u8> = Vec::new();
        let mut stream_error = String::new();
        loop {
            match tokio::time::timeout(
                Duration::from_secs(idle_secs.max(1)),
                upstream.next(),
            )
            .await
            {
                Ok(Some(Ok(bytes))) => {
                    if is_sse && first_token_ms.is_none() {
                        first_token_ms = Some(meta.started.elapsed().as_millis() as i64);
                    }
                    response_bytes += bytes.len();
                    if is_sse {
                        usage_tap.feed(&bytes);
                    } else if head_buf.len() < 256 * 1024 {
                        let take = (256 * 1024 - head_buf.len()).min(bytes.len());
                        head_buf.extend_from_slice(&bytes[..take]);
                    }
                    if tx.send(Ok(bytes)).await.is_err() {
                        stream_error = "客户端断开".into();
                        break;
                    }
                }
                Ok(Some(Err(e))) => {
                    stream_error = format!("上游读取失败: {e}");
                    let net = Arc::clone(&network);
                    let base = base.clone();
                    tokio::spawn(async move {
                        net.notify_stream_failure(&base, path_was_proxy, ProxyPolicy::Proxy)
                            .await;
                    });
                    let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    stream_error = format!("上游流空闲超时（{}s）", idle_secs.max(1));
                    let net = Arc::clone(&network);
                    let base = base.clone();
                    tokio::spawn(async move {
                        net.notify_stream_failure(&base, path_was_proxy, ProxyPolicy::Proxy)
                            .await;
                    });
                    break;
                }
            }
        }
        let mut usage = if status_code < 400 {
            usage_tap.usage().unwrap_or_default()
        } else {
            TokenUsage::default()
        };
        if usage.total_tokens() == 0 && status_code < 400 {
            if !is_sse && !head_buf.is_empty() {
                if let Some(u) = usage_from_anthropic_json(&head_buf) {
                    if u.total_tokens() > 0 {
                        usage = u;
                    }
                }
            }
            if usage.total_tokens() == 0 && response_bytes > 0 {
                usage = usage_tap.fallback_usage(meta.input_chars, response_bytes);
            }
        }
        let error_text = if !stream_error.is_empty() {
            stream_error.clone()
        } else if status_code >= 400 {
            official_error_summary(status_code, &head_buf)
        } else {
            String::new()
        };
        let log_status = if !stream_error.is_empty() && status_code < 400 {
            502
        } else {
            status_code as i64
        };
        let network_label = if path_was_proxy { "proxy" } else { "direct" };
        record_official_log(
            &meta,
            CLAUDE_OFFICIAL_PROVIDER,
            log_status,
            Some(status_code as i64),
            first_token_ms,
            meta.started.elapsed().as_millis() as i64,
            &usage,
            &error_text,
            network_label,
        );
    });
    let mut out = builder
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap_or_else(|_| {
            api_error(
                Protocol::Anthropic,
                502,
                "构造官方上游响应失败",
                "upstream_error",
                "official_proxy_failed",
                &[],
            )
        });
    out.headers_mut()
        .insert("x-tierbend-path", HeaderValue::from_static("official"));
    out
}

/// Claude 官方模型请求透明直通 `{base}/v1/messages`：仅在本机回环监听下允许；
/// 临时只读 `~/.claude/.credentials.json` 的 accessToken 作为 Bearer，不保存、不刷新、
/// 不打印、不落盘；缺凭据直接 401，绝不回落池子。响应状态/头/SSE/JSON 原样透传。
#[allow(clippy::too_many_arguments)]
async fn forward_claude_official_messages(
    state: AppState,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    payload: &Value,
    raw: &[u8],
    guard: AdmissionGuard,
    _scope: Option<&str>,
    meta: OfficialLogMeta,
) -> Response {
    if !claude_official_loopback(&state.cfg) {
        let msg = "Claude 官方模型转发仅在本机回环监听下可用";
        record_official_log(
            &meta,
            CLAUDE_OFFICIAL_PROVIDER,
            403,
            None,
            None,
            meta.started.elapsed().as_millis() as i64,
            &TokenUsage::default(),
            msg,
            "none",
        );
        return api_error(
            Protocol::Anthropic,
            403,
            msg,
            "permission_error",
            "official_loopback_only",
            &[],
        );
    }
    let Some(token) = state.agents.claude_official_access_token() else {
        let msg = "缺少 Claude Code 登录凭据（~/.claude/.credentials.json）";
        record_official_log(
            &meta,
            CLAUDE_OFFICIAL_PROVIDER,
            401,
            None,
            None,
            meta.started.elapsed().as_millis() as i64,
            &TokenUsage::default(),
            msg,
            "none",
        );
        return api_error(
            Protocol::Anthropic,
            401,
            msg,
            "authentication_error",
            "official_auth_missing",
            &[],
        );
    };
    // 请求体仅去掉 model 末尾的 `[1m]`/`[1M]` 标记，其余原样转发。
    let mut stripped_model = false;
    let body_bytes: Vec<u8> = {
        let model = payload.get("model").and_then(Value::as_str).unwrap_or("");
        let trimmed = model.trim();
        if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case("[1m]") {
            let mut patched = payload.clone();
            if let Some(obj) = patched.as_object_mut() {
                obj.insert(
                    "model".into(),
                    Value::String(trimmed[..trimmed.len() - 4].trim_end().to_string()),
                );
            }
            stripped_model = true;
            serde_json::to_vec(&patched).unwrap_or_else(|_| raw.to_vec())
        } else {
            raw.to_vec()
        }
    };
    let _ = stripped_model;
    let base = claude_official_base();
    let mut path = match official_path(&state, &base).await {
        Ok(p) => p,
        Err(e) => {
            record_official_log(
                &meta,
                CLAUDE_OFFICIAL_PROVIDER,
                502,
                None,
                None,
                meta.started.elapsed().as_millis() as i64,
                &TokenUsage::default(),
                &e,
                "unknown",
            );
            return api_error(
                Protocol::Anthropic,
                502,
                e,
                "upstream_error",
                "official_network_unavailable",
                &[],
            );
        }
    };
    let url = match uri.query() {
        Some(q) if !q.is_empty() => format!("{base}/v1/messages?{q}"),
        _ => format!("{base}/v1/messages"),
    };
    // anthropic-beta 必须包含 oauth-2025-04-20（保留客户端其余 beta）；缺失时补 anthropic-version。
    let existing_beta = headers
        .get("anthropic-beta")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let beta_has_oauth = existing_beta
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case("oauth-2025-04-20"));
    let beta_header = if beta_has_oauth {
        existing_beta.clone()
    } else if existing_beta.is_empty() {
        "oauth-2025-04-20".to_string()
    } else {
        format!("{existing_beta},oauth-2025-04-20")
    };
    let need_version = !headers.contains_key("anthropic-version");
    let body = Bytes::from(body_bytes);
    let mut retried_path = false;
    let resp = loop {
        let mut req = path.client.post(&url);
        for (name, value) in headers.iter() {
            if !claude_official_forward_header(name.as_str()) {
                continue;
            }
            if name.as_str().eq_ignore_ascii_case("anthropic-beta") {
                continue;
            }
            if let (Ok(n), Ok(v)) = (
                reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()),
                reqwest::header::HeaderValue::from_bytes(value.as_bytes()),
            ) {
                req = req.header(n, v);
            }
        }
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&beta_header) {
            req = req.header("anthropic-beta", v);
        }
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
            req = req.header(reqwest::header::AUTHORIZATION, v);
        }
        if need_version {
            req = req.header("anthropic-version", "2023-06-01");
        }
        match tokio::time::timeout(
            Duration::from_secs(180),
            req.body(body.clone()).send(),
        )
        .await
        {
            Ok(Ok(r)) => {
                let status = r.status().as_u16();
                if !retried_path && official_path_failure_status(status) {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.label() != path.decision.label() {
                            retried_path = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                if !official_path_failure_status(status) {
                    state
                        .network
                        .note_success(&base, &path, ProxyPolicy::Proxy);
                }
                break r;
            }
            Ok(Err(e)) => {
                if !retried_path {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.label() != path.decision.label() {
                            retried_path = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                let msg = format!("官方上游连接失败: {e}");
                record_official_log(
                    &meta,
                    CLAUDE_OFFICIAL_PROVIDER,
                    502,
                    None,
                    None,
                    meta.started.elapsed().as_millis() as i64,
                    &TokenUsage::default(),
                    &msg,
                    "unknown",
                );
                return api_error(
                    Protocol::Anthropic,
                    502,
                    msg,
                    "upstream_error",
                    "official_connect_failed",
                    &[],
                );
            }
            Err(_) => {
                if !retried_path {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.label() != path.decision.label() {
                            retried_path = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                let msg = "官方上游超时";
                record_official_log(
                    &meta,
                    CLAUDE_OFFICIAL_PROVIDER,
                    504,
                    None,
                    None,
                    meta.started.elapsed().as_millis() as i64,
                    &TokenUsage::default(),
                    msg,
                    "unknown",
                );
                return api_error(
                    Protocol::Anthropic,
                    504,
                    msg,
                    "upstream_error",
                    "official_timeout",
                    &[],
                );
            }
        }
    };
    let idle = state.cfg.pool.stream_idle_timeout_seconds;
    let path_was_proxy = path.decision.kind == "proxy";
    let stream_requested = meta.stream;
    proxy_claude_official_response(
        resp,
        Some(guard),
        idle,
        Arc::clone(&state.network),
        base,
        path_was_proxy,
        stream_requested,
        meta,
    )
    .await
}

/// 官方路由下 Codex 拉取模型列表（GET /v1/models）时转发到 ChatGPT 官方列表；失败时返回空列表
/// 让 Codex 回退到自带目录。
async fn forward_codex_official_models(
    state: &AppState,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
) -> Response {
    let base = codex_official_base();
    let mut path = match official_path(state, &base).await {
        Ok(p) => p,
        Err(_) => return Json(models_payload(&[])).into_response(),
    };
    let url = match uri.query() {
        Some(q) if !q.is_empty() => format!("{base}/models?{q}"),
        _ => format!("{base}/models"),
    };
    let mut retried_path = false;
    loop {
        let mut req = path.client.get(&url).timeout(Duration::from_secs(15));
        for (name, value) in headers.iter() {
            if !official_forward_header(name.as_str()) {
                continue;
            }
            if let (Ok(n), Ok(v)) = (
                reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()),
                reqwest::header::HeaderValue::from_bytes(value.as_bytes()),
            ) {
                req = req.header(n, v);
            }
        }
        if !headers.contains_key("chatgpt-account-id") {
            if let Some(auth) = state.agents.codex_official_auth() {
                if let Some(account_id) = auth.account_id.as_deref() {
                    if let Ok(v) = reqwest::header::HeaderValue::from_str(account_id) {
                        req = req.header("chatgpt-account-id", v);
                    }
                }
            }
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if !retried_path && official_path_failure_status(status) {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.label() != path.decision.label() {
                            retried_path = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                if !official_path_failure_status(status) {
                    state
                        .network
                        .note_success(&base, &path, ProxyPolicy::Proxy);
                }
                let content_type = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                match read_body_bytes(resp, 8 * 1024 * 1024).await {
                    Ok(body) => {
                        let mut out = Response::builder()
                            .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK))
                            .header(header::CONTENT_TYPE, content_type)
                            .body(Body::from(body))
                            .unwrap_or_else(|_| Json(models_payload(&[])).into_response());
                        out.headers_mut()
                            .insert("x-tierbend-path", HeaderValue::from_static("official"));
                        return out;
                    }
                    Err(_) => {
                        if !retried_path {
                            if let Some(alt) = state
                                .network
                                .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                                .await
                            {
                                if alt.decision.label() != path.decision.label() {
                                    retried_path = true;
                                    path = alt;
                                    continue;
                                }
                            }
                        }
                        return Json(models_payload(&[])).into_response();
                    }
                }
            }
            Err(_) => {
                if !retried_path {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.label() != path.decision.label() {
                            retried_path = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                return Json(models_payload(&[])).into_response();
            }
        }
    }
}

async fn read_body_bytes(resp: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(item) = stream.next().await {
        match item {
            Ok(b) => {
                if out.len() + b.len() > limit {
                    return Err("响应超过上限".into());
                }
                out.extend_from_slice(&b);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(out)
}

async fn send_sse(
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    data: Vec<u8>,
) -> bool {
    if data.is_empty() {
        return true;
    }
    tx.send(Ok(Bytes::from(data))).await.is_ok()
}

async fn send_sse_with_bridge(
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    bridge: &mut Option<SequentialReasoningStream>,
    compaction: &mut Option<translate::CompactionStreamRewriter>,
    data: Vec<u8>,
) -> bool {
    let data = match bridge.as_mut() {
        Some(b) => b.feed(&data),
        None => data,
    };
    let out = match compaction.as_mut() {
        Some(b) => b.feed(&data),
        None => data,
    };
    if out.is_empty() {
        true
    } else {
        send_sse(tx, out).await
    }
}

/// 跟踪原始 Responses SSE 流是否出现过终态事件（completed/incomplete/failed/error）。
#[derive(Default)]
struct ResponsesTerminalTap {
    line: Vec<u8>,
    terminal: bool,
    error: Option<String>,
}

impl ResponsesTerminalTap {
    fn feed(&mut self, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        let mut start = 0usize;
        while let Some(pos) = raw[start..].iter().position(|&b| b == b'\n') {
            let end = start + pos;
            self.line.extend_from_slice(&raw[start..end]);
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            self.process_line();
            self.line.clear();
            start = end + 1;
        }
        if start < raw.len() {
            self.line.extend_from_slice(&raw[start..]);
        }
    }

    fn process_line(&mut self) {
        let Ok(text) = std::str::from_utf8(&self.line) else {
            return;
        };
        let Some(rest) = text.strip_prefix("data:") else {
            return;
        };
        let data = rest.trim();
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        let Ok(ev) = serde_json::from_str::<Value>(data) else {
            return;
        };
        match ev.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "response.completed" | "response.incomplete" => {
                self.terminal = true;
            }
            "response.failed" | "error" => {
                self.terminal = true;
                let err = ev
                    .get("error")
                    .or_else(|| ev.get("response").and_then(|r| r.get("error")))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let message = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| err.to_string());
                self.error = Some(message);
            }
            _ => {}
        }
    }

    fn terminal_status(&mut self) -> (bool, Option<String>) {
        if !self.line.is_empty() {
            self.process_line();
            self.line.clear();
        }
        (self.terminal, self.error.clone())
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_to_client(
    state: AppState,
    resp: reqwest::Response,
    provider: crate::config::ProviderConfig,
    account: crate::config::AccountConfig,
    lease: Lease,
    alias: String,
    protocol: Protocol,
    agent: String,
    app: String,
    affinity_key: String,
    is_compact: bool,
    subagent: bool,
    started: Instant,
    attempts: usize,
    attempt_trace: Vec<Value>,
    in_chars: usize,
    aggregation: String,
    path_label: String,
    base_url: String,
    proxy_policy: ProxyPolicy,
    path_was_proxy: bool,
    sequential_reasoning: bool,
    compaction_rewrite: bool,
    guard: AdmissionGuard,
    _content_type: String,
) -> Response {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
    let cfg = Arc::clone(&state.cfg);
    let pool = Arc::clone(&state.pool);
    let store = Arc::clone(&state.store);
    let network = Arc::clone(&state.network);
    let stream_idle = state.cfg.pool.stream_idle_timeout_seconds.max(1);
    let upstream_model = lease.target.upstream_model.clone();
    let provider_name = provider.name.clone();
    let account_name = lease.account.clone();
    let decision = lease.decision.clone();

    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .unwrap();
    add_pool_headers(&mut response, &provider_name, &account_name, &path_label, &decision);

    tokio::spawn(async move {
        let _guard = guard;
        let mut upstream_stream = resp.bytes_stream();
        let mut translator: Option<ChatStreamTranslator> = if provider.wire == Wire::Chat {
            Some(ChatStreamTranslator::new(&alias))
        } else {
            None
        };
        let mut anthropic: Option<ResponsesToAnthropicStream> = if protocol == Protocol::Anthropic {
            Some(ResponsesToAnthropicStream::new(&alias))
        } else {
            None
        };
        let mut chat: Option<translate::ResponsesToChatStream> = if protocol == Protocol::Chat {
            Some(translate::ResponsesToChatStream::new(&alias))
        } else {
            None
        };
        let mut reasoning_bridge = if sequential_reasoning && protocol == Protocol::Responses {
            Some(SequentialReasoningStream::default())
        } else {
            None
        };
        let mut compaction_bridge = if compaction_rewrite && protocol == Protocol::Responses {
            Some(translate::CompactionStreamRewriter::default())
        } else {
            None
        };
        let mut usage_tap = UsageTap::default();
        let mut raw_terminal = ResponsesTerminalTap::default();
        let mut first_token_ms: Option<i64> = None;
        let mut stream_error = String::new();
        let mut response_bytes = 0usize;
        let mut path_broken = false;

        loop {
            let next = tokio::time::timeout(
                Duration::from_secs(stream_idle),
                upstream_stream.next(),
            )
            .await;
            let chunk = match next {
                Ok(Some(Ok(b))) => b,
                Ok(Some(Err(e))) => {
                    stream_error = format!("上游读取失败: {e}");
                    path_broken = true;
                    emit_stream_error(&tx, protocol, &stream_error).await;
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    stream_error = format!("上游流空闲超时（{stream_idle}s）");
                    path_broken = true;
                    emit_stream_error(&tx, protocol, &stream_error).await;
                    break;
                }
            };
            if first_token_ms.is_none() {
                first_token_ms = Some(started.elapsed().as_millis() as i64);
            }
            response_bytes += chunk.len();
            if let Some(tr) = translator.as_mut() {
                let events = tr.feed(&chunk);
                if !events.is_empty() {
                    let out = if let Some(anth) = anthropic.as_mut() {
                        anth.feed(&events)
                    } else if let Some(ch) = chat.as_mut() {
                        ch.feed(&events)
                    } else {
                        events
                    };
                    if !send_sse_with_bridge(&tx, &mut reasoning_bridge, &mut compaction_bridge, out).await {
                        stream_error = "客户端断开".into();
                        break;
                    }
                }
            } else if let Some(anth) = anthropic.as_mut() {
                usage_tap.feed(&chunk);
                let out = anth.feed(&chunk);
                if !send_sse_with_bridge(&tx, &mut reasoning_bridge, &mut compaction_bridge, out).await {
                    stream_error = "客户端断开".into();
                    break;
                }
            } else if let Some(ch) = chat.as_mut() {
                usage_tap.feed(&chunk);
                let out = ch.feed(&chunk);
                if !send_sse_with_bridge(&tx, &mut reasoning_bridge, &mut compaction_bridge, out).await {
                    stream_error = "客户端断开".into();
                    break;
                }
            } else {
                usage_tap.feed(&chunk);
                raw_terminal.feed(&chunk);
                if !send_sse_with_bridge(&tx, &mut reasoning_bridge, &mut compaction_bridge, chunk.to_vec()).await {
                    stream_error = "客户端断开".into();
                    break;
                }
            }
        }

        if path_broken {
            let network = Arc::clone(&network);
            let base = base_url.clone();
            tokio::spawn(async move {
                network
                    .notify_stream_failure(&base, path_was_proxy, proxy_policy)
                    .await;
            });
        }

        // 收尾事件：只有收到上游终态事件才允许补完成事件。上游提前断开/EOF 时不能
        // 伪造 message_stop / response.completed，否则 Claude Code 等客户端会把截断的
        // 回答当成功继续执行，且请求日志误记 200。
        if stream_error.is_empty() {
            if let Some(tr) = translator.as_mut() {
                if tr.has_terminal_event() {
                    let events = tr.finish();
                    if !events.is_empty() {
                        let out = if let Some(anth) = anthropic.as_mut() {
                            anth.feed(&events)
                        } else if let Some(ch) = chat.as_mut() {
                            ch.feed(&events)
                        } else {
                            events
                        };
                        if !send_sse_with_bridge(&tx, &mut reasoning_bridge, &mut compaction_bridge, out).await {
                            stream_error = "客户端断开".into();
                        }
                    }
                    if let Some(err) = tr.error_message() {
                        stream_error = err.to_string();
                    }
                } else {
                    stream_error = "上游流提前结束：缺少终态事件（finish_reason/[DONE]）".into();
                    emit_stream_error(&tx, protocol, &stream_error).await;
                }
            } else if let Some(anth) = anthropic.as_mut() {
                if anth.has_terminal_event() {
                    if let Some(err) = anth.error_message() {
                        stream_error = err.to_string();
                    } else {
                        let out = anth.finish();
                        let _ = send_sse_with_bridge(&tx, &mut reasoning_bridge, &mut compaction_bridge, out).await;
                    }
                } else {
                    stream_error = "上游流提前结束：缺少 response.completed/incomplete 终态事件".into();
                    emit_stream_error(&tx, protocol, &stream_error).await;
                }
            } else if let Some(ch) = chat.as_mut() {
                if ch.has_terminal_event() {
                    if let Some(err) = ch.error_message() {
                        stream_error = err.to_string();
                    } else {
                        let out = ch.finish();
                        let _ = send_sse_with_bridge(&tx, &mut reasoning_bridge, &mut compaction_bridge, out).await;
                    }
                } else {
                    stream_error = "上游流提前结束：缺少 response.completed/incomplete 终态事件".into();
                    emit_stream_error(&tx, protocol, &stream_error).await;
                }
            } else {
                let (terminal, terminal_error) = raw_terminal.terminal_status();
                if terminal {
                    if let Some(err) = terminal_error {
                        stream_error = err;
                    }
                } else {
                    stream_error = "上游流提前结束：缺少 response.completed/incomplete 终态事件".into();
                    emit_stream_error(&tx, protocol, &stream_error).await;
                }
            }
        }
        if let Some(bridge) = reasoning_bridge.as_mut() {
            let tail = bridge.finish();
            if !tail.is_empty() {
                let tail = match compaction_bridge.as_mut() {
                    Some(cb) => cb.feed(&tail),
                    None => tail,
                };
                if !tail.is_empty() {
                    let _ = send_sse(&tx, tail).await;
                }
            }
        }
        if let Some(cb) = compaction_bridge.as_mut() {
            let tail = cb.finish();
            if !tail.is_empty() {
                let _ = send_sse(&tx, tail).await;
            }
        }
        drop(tx);

        // 用量提取
        let mut usage = if let Some(tr) = translator.as_ref() {
            let u = tr.usage_summary();
            if u.total_tokens() > 0 {
                u
            } else {
                anthropic
                    .as_ref()
                    .map(|a| a.usage_summary())
                    .filter(|u| u.total_tokens() > 0)
                    .or_else(|| usage_tap.usage())
                    .unwrap_or_default()
            }
        } else if let Some(anth) = anthropic.as_ref() {
            let u = anth.usage_summary();
            if u.total_tokens() > 0 {
                u
            } else {
                usage_tap.usage().unwrap_or_default()
            }
        } else {
            usage_tap.usage().unwrap_or_default()
        };
        if usage.total_tokens() == 0 {
            if let Some(ch) = chat.as_ref() {
                let u = ch.usage_summary();
                if u.total_tokens() > 0 {
                    usage = u;
                }
            }
        }
        if usage.total_tokens() == 0 {
            usage = usage_tap.fallback_usage(in_chars, response_bytes);
        }
        let weighted = usage_weight(
            &cfg,
            &account,
            &provider,
            &alias,
            &upstream_model,
            &usage,
        );
        let cost = raw_cost(&usage, cfg.price_for(&alias, &upstream_model), provider.input_includes_cache);
        let new_input = new_input_tokens(&provider, &usage);
        let _ = store.record_request(&RequestLog {
            route: alias.clone(),
            client_protocol: protocol.as_str().into(),
            aggregation,
            agent,
            app,
            provider: provider_name,
            account: account_name,
            upstream_model,
            affinity_key,
            status: if stream_error.is_empty() { 200 } else { 502 },
            upstream_status: Some(200),
            stream: true,
            first_token_ms,
            duration_ms: started.elapsed().as_millis() as i64,
            input_tokens: usage.input_tokens as i64,
            output_tokens: usage.output_tokens as i64,
            cache_read_tokens: usage.cache_read_tokens as i64,
            cache_create_tokens: usage.cache_create_tokens as i64,
            reasoning_tokens: usage.reasoning_tokens as i64,
            usage_estimated: usage.estimated,
            weighted_units: weighted,
            new_input_tokens: new_input,
            cost,
            retries: attempts.saturating_sub(1) as i64,
            compact: is_compact,
            subagent,
            path: path_label,
            error: stream_error,
            attempts: attempt_trace,
            decision,
        });
        pool.release(&lease, Some(usage.total_tokens() as f64));
    });
    response
}

async fn emit_stream_error(
    tx: &mpsc::Sender<Result<Bytes, std::io::Error>>,
    protocol: Protocol,
    message: &str,
) {
    let data = match protocol {
        Protocol::Anthropic => translate::anthropic_event(
            "error",
            &json!({"type": "error", "error": {"type": "api_error", "message": message}}),
        ),
        Protocol::Responses => translate::sse_event(
            "error",
            &json!({"type": "error", "message": message, "code": "upstream_stream_error"}),
        ),
        Protocol::Chat => format!(
            "data: {}\n\n",
            json!({"error": {"message": message, "type": "api_error"}})
        )
        .into_bytes(),
    };
    let _ = send_sse(tx, data).await;
}

// ================================================================ 运维 API

async fn healthz(State(shared): State<SharedState>) -> Response {
    let state = snapshot(&shared);
    let db_ok = state.store.ping();
    let accounts = state.pool.snapshot();
    let total = accounts.len();
    let disabled = accounts
        .iter()
        .filter(|a| a.get("state").and_then(|v| v.as_str()) == Some("disabled"))
        .count();
    let cooldown = accounts
        .iter()
        .filter(|a| a.get("state").and_then(|v| v.as_str()) == Some("cooldown"))
        .count();
    let live_quota_accounts = accounts
        .iter()
        .filter(|a| {
            a.get("name")
                .and_then(|v| v.as_str())
                .map(|n| state.pool.live_quota(n).is_some())
                .unwrap_or(false)
        })
        .count();
    let status = if db_ok { "ok" } else { "degraded" };
    let code = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(json!({
            "status": status,
            "db": if db_ok { "ok" } else { "unavailable" },
            "version": env!("CARGO_PKG_VERSION"),
            "uptime_seconds": now_ts() - state.started_at,
            "accounts": {
                "total": total,
                "enabled": total.saturating_sub(disabled),
                "disabled": disabled,
                "cooldown": cooldown,
            },
            "live_quota_accounts": live_quota_accounts,
        })),
    )
        .into_response()
}

fn host_without_port(host: &str) -> String {
    let h = host.trim();
    if let Some(rest) = h.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return format!("[{}]", &rest[..end]).to_ascii_lowercase();
        }
    }
    h.split(':').next().unwrap_or("").to_ascii_lowercase()
}

fn host_is_allowed(cfg: &Config, host_header: &str) -> bool {
    let host = host_without_port(host_header);
    if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]") {
        return true;
    }
    let configured = host_without_port(&cfg.server.host);
    if !configured.is_empty() && host == configured {
        return true;
    }
    // 绑定 0.0.0.0 供局域网访问时，允许 IP 字面量；域名必须与配置 host 一致，防 DNS rebinding。
    host.trim_matches(|c| c == '[' || c == ']')
        .parse::<std::net::IpAddr>()
        .is_ok()
}

/// 管理 API 的本地来源校验：Host 白名单 + 拒绝跨站 Origin / Sec-Fetch-Site。
fn admin_request_allowed(cfg: &Config, headers: &HeaderMap) -> Result<(), String> {
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    if host.is_empty() {
        return Err("缺少 Host 请求头".into());
    }
    if !host_is_allowed(cfg, &host) {
        return Err(format!("Host 不被允许: {host}"));
    }
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        let s = site.trim().to_ascii_lowercase();
        if !matches!(s.as_str(), "same-origin" | "same-site" | "none") {
            return Err("拒绝跨站管理请求".into());
        }
    }
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        let origin = origin.trim();
        if origin.eq_ignore_ascii_case("null") {
            return Err("拒绝跨源管理请求".into());
        }
        if !origin.is_empty() {
            let expected = format!("http://{}", host.to_ascii_lowercase());
            if !origin.trim_end_matches('/').eq_ignore_ascii_case(&expected) {
                return Err(format!("拒绝跨源管理请求: {origin}"));
            }
        }
    }
    Ok(())
}

async fn api_auth_guard(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if let Err(reason) = admin_request_allowed(&state.cfg, headers) {
        return Some(api_error(
            Protocol::Responses,
            403,
            reason,
            "permission_error",
            "forbidden_origin",
            &[],
        ));
    }
    if check_admin(&state.cfg, headers) {
        None
    } else {
        Some(api_error(
            Protocol::Responses,
            401,
            "面板口令无效",
            "authentication_error",
            "unauthorized",
            &[],
        ))
    }
}

fn overview_warnings(cfg: &Config) -> Value {
    let mut groups: HashMap<String, Vec<Value>> = HashMap::new();
    for p in cfg.providers.values() {
        for a in &p.accounts {
            if !a.resolved_key.is_empty() {
                groups
                    .entry(a.resolved_key.clone())
                    .or_default()
                    .push(json!({
                        "name": a.name,
                        "provider": p.name,
                        "key_masked": a.display_key,
                    }));
            }
        }
    }
    let duplicates: Vec<Value> = groups
        .into_values()
        .filter(|v| v.len() > 1)
        .map(|accounts| {
            let masked = accounts
                .first()
                .and_then(|v| v.get("key_masked"))
                .cloned()
                .unwrap_or(Value::Null);
            json!({"key_masked": masked, "accounts": accounts})
        })
        .collect();
    json!({ "duplicate_keys": duplicates })
}

async fn api_overview(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let now = now_ts();
    let stats_24h = state.store.stats_since(now - 86_400);
    let stats_all = state.store.stats_since(0);
    let hourly = state.store.hourly_usage_since(now - 86_400);
    let accounts = state.pool.snapshot();
    let quotas = state.pool.quota_snapshots();
    let routes: Vec<Value> = state
        .cfg
        .routes
        .iter()
        .map(|(alias, r)| {
            json!({
                "alias": alias,
                "targets": r.targets.iter().map(|t| json!({
                    "provider": t.provider,
                    "upstream_model": t.upstream_model,
                    "priority": t.priority,
                    "wire": state.cfg.providers.get(&t.provider).map(|p| p.wire.as_str()).unwrap_or(""),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let policies = &state.cfg.pool.quota;
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "started_at": state.started_at,
        "uptime_seconds": now - state.started_at,
        "server": {
            "host": state.cfg.server.host,
            "port": state.cfg.server.port,
            "db_path": crate::config::resolve_db_path(&state.cfg).to_string_lossy(),
            "config_path": state.cfg.path.to_string_lossy(),
        },
        "summary_24h": stats_24h,
        "summary_all": stats_all,
        "hourly": hourly,
        "accounts": accounts,
        "quotas": quotas,
        "default_model": state.cfg.default_route_model(),
        "routes": routes,
        "pricing_unit": state.cfg.pricing.unit,
        "network": {
            "mode": format!("{:?}", state.cfg.network.proxy.mode).to_lowercase(),
            "candidates": network::candidates(&state.cfg.network.proxy),
            "decisions": state.network.snapshot(),
        },
        "quota_policy": {
            "hard_floor": policies.hard_floor,
            "free_first": policies.free_first,
            "below_floor": match policies.below_floor { BelowFloor::Reject => "reject", BelowFloor::Emergency => "emergency" },
            "sync": match policies.sync { SyncMode::Pace => "pace", SyncMode::Equal => "equal" },
        },
        "pricing_currency": state.cfg.pricing.currency,
        "pricing_currency_symbol": state.cfg.pricing.currency_symbol,
        "cost_source": "local-estimate",
        "maintenance": {
            "log_retention_days": state.cfg.server.log_retention_days,
        },
        "warnings": overview_warnings(&state.cfg),
        "admission": state.admission.snapshot(),
        "presets_count": allowed_presets().len(),
        "language": state.cfg.server.language,
        "effective_language": crate::i18n::resolve_language(&state.cfg.server.language).code(),
        "system_locale": crate::i18n::system_locale(),
    }))
    .into_response()
}

async fn api_usage(
    State(shared): State<SharedState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let range = q.get("range").map(|s| s.as_str()).unwrap_or("today");
    let provider = q.get("provider").map(|s| s.as_str());
    let model = q.get("model").map(|s| s.as_str());
    let app = q.get("app").map(|s| s.as_str());
    Json(crate::analytics::usage_payload(
        &state.cfg,
        &state.store,
        &state.pool,
        range,
        provider,
        model,
        app,
    ))
    .into_response()
}

async fn api_quota(
    State(shared): State<SharedState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let force = q
        .get("refresh")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    let payload =
        crate::quota_live::quota_payload(&state.cfg, &state.pool, &state.network, &state.store, force).await;
    Json(payload).into_response()
}

async fn api_official_quota(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let payload = crate::official_quota::official_quota_payload(
        &state.agents,
        &state.network,
        &state.store,
        now_ts(),
    )
    .await;
    Json(payload).into_response()
}

async fn api_quota_history(
    State(shared): State<SharedState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let window = q.get("window").map(String::as_str).unwrap_or("monthly");
    let axis = q.get("axis").map(String::as_str).unwrap_or("month");
    if !matches!(window, "monthly" | "month" | "weekly" | "week" | "5h" | "rolling")
        || !matches!(axis, "5h" | "day" | "week" | "month")
    {
        return api_error(
            Protocol::Responses,
            400,
            "无效的 window 或 axis 参数",
            "invalid_request_error",
            "invalid_query",
            &[],
        );
    }
    let now = now_ts();
    Json(crate::quota_live::quota_history(
        &state.cfg,
        &state.pool,
        &state.store,
        window,
        axis,
        now,
    ))
    .into_response()
}

async fn api_requests(
    State(shared): State<SharedState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let format = q.get("format").map(|s| s.as_str()).unwrap_or("json");
    let export = format.eq_ignore_ascii_case("csv");
    let limit = if export {
        q.get("limit")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(5000)
            .clamp(1, 50_000)
    } else {
        q.get("limit")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(80)
            .clamp(1, 500)
    };
    let range = q.get("range").map(|s| s.as_str()).unwrap_or("all");
    let ok = q.get("ok").and_then(|s| match s.trim().to_lowercase().as_str() {
        "true" | "1" | "ok" | "success" => Some(true),
        "false" | "0" | "error" | "failed" => Some(false),
        _ => None,
    });
    let filter = LogFilter {
        start: if range == "all" { None } else { Some(crate::analytics::range_start(range)) },
        provider: q.get("provider").cloned(),
        model: q.get("model").cloned(),
        app: q.get("app").cloned(),
        ok,
    };
    let rows = state.store.recent_requests_filtered(limit, &filter);
    if export {
        let csv = requests_to_csv(&rows);
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/csv; charset=utf-8")
            .header(
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"tierbend-requests.csv\"",
            )
            .body(Body::from(format!("\u{feff}{csv}")))
            .unwrap();
    }
    Json(json!({"requests": rows})).into_response()
}

fn csv_cell(value: &Value) -> String {
    let text = match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if text.contains(',') || text.contains('"') || text.contains('\n') || text.contains('\r') {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

fn requests_to_csv(rows: &[Value]) -> String {
    const COLS: &[&str] = &[
        "id", "ts", "route", "client_protocol", "app", "provider", "account", "upstream_model",
        "status", "upstream_status", "stream", "duration_ms", "first_token_ms", "input_tokens",
        "new_input_tokens", "output_tokens", "cache_read_tokens", "cache_create_tokens",
        "reasoning_tokens", "weighted_units", "cost", "retries", "compact", "path", "error",
        "attempts", "decision",
    ];
    let mut out = String::from(COLS.join(","));
    out.push('\n');
    for row in rows {
        let line: Vec<String> = COLS
            .iter()
            .map(|c| csv_cell(row.get(*c).unwrap_or(&Value::Null)))
            .collect();
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

async fn api_bindings(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    Json(json!({"bindings": state.store.bindings(200)})).into_response()
}

/// 预设列表：OAuth-only（仅官方登录、无法用 API Key 加入聚合池）的条目直接剔除。
fn allowed_presets() -> Vec<Value> {
    let mut presets: Vec<Value> = serde_yaml::from_str(PRESETS_YAML).unwrap_or_default();
    presets.retain(|p| {
        p.get("quota")
            .and_then(|q| q.get("kind"))
            .and_then(Value::as_str)
            != Some("official_login_only")
    });
    presets
}

async fn api_presets(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    Json(json!({"presets": allowed_presets()})).into_response()
}

async fn api_network(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let s = &state.cfg.network.proxy;
    let snap = state.network.snapshot();
    let providers: Vec<Value> = state
        .cfg
        .providers
        .values()
        .map(|p| {
            json!({
                "name": p.name,
                "base_url": p.base_url,
                "policy": format!("{:?}", p.proxy.unwrap_or(ProxyPolicy::Auto)).to_lowercase(),
                "learned_path": state.network.hint_path(&p.base_url),
            })
        })
        .collect();
    Json(json!({
        "settings": {
            "mode": format!("{:?}", s.mode).to_lowercase(),
            "url": s.url,
            "candidates": s.candidates,
            "ports": s.ports,
            "probe_url": s.probe_url,
            "failure_probe_debounce_seconds": s.failure_probe_debounce_seconds,
            "probe_timeout_seconds": s.probe_timeout_seconds,
        },
        "detected_candidates": network::candidates(s),
        "proxy": snap["global"],
        "provider_routes": snap["provider_routes"],
        "providers": providers,
        "decisions": snap,
    }))
    .into_response()
}

async fn api_network_probe(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let snap = state.network.probe_now().await;
    Json(json!({
        "ok": true,
        "proxy": snap["global"],
        "provider_routes": snap["provider_routes"],
        "decisions": snap,
    }))
    .into_response()
}

async fn api_config(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let cfg = &state.cfg;
    Json(json!({
        "path": cfg.path.to_string_lossy(),
        "server": {
            "host": cfg.server.host,
            "port": cfg.server.port,
            "max_inflight": cfg.server.max_inflight,
            "max_body_mb": cfg.server.max_body_mb,
            "max_inflight_mb": cfg.server.max_inflight_mb,
            "idle_timeout_seconds": cfg.server.idle_timeout_seconds,
            "has_client_keys": !cfg.server.client_keys.is_empty(),
            "client_key": cfg.server.client_keys.first().cloned().unwrap_or_default(),
            "client_key_auto": cfg.server.client_key_auto,
            "has_dashboard_token": !cfg.server.dashboard_token.is_empty(),
            "dashboard_token_auto": cfg.server.dashboard_token_auto,
            "log_retention_days": cfg.server.log_retention_days,
            "default_model": cfg.default_route_model(),
            "language": cfg.server.language,
        },
        "language": cfg.server.language,
        "effective_language": crate::i18n::resolve_language(&cfg.server.language).code(),
        "system_locale": crate::i18n::system_locale(),
        "pool": {
            "strategy": cfg.pool.strategy,
            "max_attempts": cfg.pool.max_attempts,
            "queue_timeout_seconds": cfg.pool.queue_timeout_seconds,
            "sticky_wait_seconds": cfg.pool.sticky_wait_seconds,
            "stream_idle_timeout_seconds": cfg.pool.stream_idle_timeout_seconds,
            "retry_status": cfg.pool.retry_status,
            "disable_status": cfg.pool.disable_status,
            "quota": {
                "hard_floor": cfg.pool.quota.hard_floor,
                "free_first": cfg.pool.quota.free_first,
                "below_floor": match cfg.pool.quota.below_floor { BelowFloor::Reject => "reject", BelowFloor::Emergency => "emergency" },
                "sync": match cfg.pool.quota.sync { SyncMode::Pace => "pace", SyncMode::Equal => "equal" },
            },
        },
        "network": {
            "mode": format!("{:?}", cfg.network.proxy.mode).to_lowercase(),
            "candidates": network::candidates(&cfg.network.proxy),
        },
        "affinity": {
            "by": cfg.affinity.by,
            "map": cfg.affinity.map,
            "ttl_seconds": cfg.affinity.ttl_seconds,
        },
        "price_unit": cfg.pricing.unit,
        "pricing_currency": cfg.pricing.currency,
        "pricing_currency_symbol": cfg.pricing.currency_symbol,
        "pricing_models": cfg.pricing.models,
        "pricing_default": cfg.pricing.default,
        "providers": cfg.providers.values().map(|p| {
            let mut headers: Vec<(&String, &String)> = p.headers.iter().collect();
            headers.sort_by(|a, b| a.0.cmp(b.0));
            json!({
                "name": p.name,
                "preset": p.preset,
                "wire": p.wire.as_str(),
                "base_url": p.url(),
                "usage_url": p.usage_url,
                "auth": format!("{:?}", p.auth).to_lowercase(),
                "proxy": p.proxy.map(|x| format!("{x:?}").to_lowercase()),
                "max_tokens_param": p.max_tokens_param,
                "billing_mode": p.effective_billing_mode(),
                "supports_reasoning_effort": p.supports_reasoning_effort,
                "reasoning_effort_levels": p.reasoning_effort_levels,
                "effective_reasoning_effort_levels": p.effective_reasoning_levels(),
                "default_reasoning_effort": p.default_reasoning_effort(),
                "input_includes_cache": p.input_includes_cache,
                "headers": headers.into_iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect::<serde_json::Map<String, Value>>(),
                "forward_headers": p.forward_headers,
                "accounts": p.accounts.iter().map(|a| {
                    let quota = a.quota.as_ref().map(|q| json!({
                        "limit": q.limit,
                        "period_seconds": q.period_seconds,
                        "settle_seconds": q.settle_seconds,
                        "reset_at": q.reset_at,
                        "model_multipliers": q.model_multipliers,
                        "hard_floor": q.hard_floor,
                    }));
                    let rl = a.rate_limit.as_ref().map(|r| json!({"rpm": r.rpm, "tpm": r.tpm}));
                    json!({
                        "name": a.name,
                        "key_masked": a.display_key,
                        "key_source": a.key_source,
                        "has_key": a.has_key(),
                        "api_key_env": a.api_key_env,
                        "max_concurrency": a.max_concurrency,
                        "weight": a.weight,
                        "proxy": a.proxy.map(|x| format!("{x:?}").to_lowercase()),
                        "quota": quota,
                        "rate_limit": rl,
                    })
                }).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
        "routes": cfg.routes.iter().map(|(alias, r)| json!({
            "alias": alias,
            "targets": r.targets.iter().map(|t| json!({
                "provider": t.provider,
                "upstream_model": t.upstream_model,
                "priority": t.priority,
                "weight": t.weight,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    }))
    .into_response()
}

async fn api_config_save(
    State(shared): State<SharedState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 128 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    let edit: config_edit::ServerEdit = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    let old_host = state.cfg.server.host.clone();
    let old_port = state.cfg.server.port;
    let next_host = edit
        .host
        .as_deref()
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| old_host.clone());
    let next_port = edit.port.unwrap_or(old_port);
    let restart_required = next_host != old_host || next_port != old_port;
    match config_edit::save_server_settings(&state.cfg, &edit) {
        Ok(cfg) => match swap_state(&shared, cfg) {
            Ok(_) => Json(json!({
                "ok": true,
                "restart_required": restart_required,
            }))
            .into_response(),
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

fn swap_state(shared: &SharedState, new_cfg: Config) -> Result<AppState, String> {
    let old_cfg = shared.read().ok().map(|s| Arc::clone(&s.cfg));
    let mut ns = AppState::new(Arc::new(new_cfg)).map_err(|e| e.to_string())?;
    let old_started = shared.read().map(|s| s.started_at).unwrap_or(ns.started_at);
    ns.started_at = old_started;
    // 密钥轮换：因 401/未配置密钥被停用的账号，在解析出的 Key 发生变化且新 Key 有效时自动恢复
    if let Some(old) = old_cfg {
        let names: Vec<String> = ns
            .cfg
            .providers
            .values()
            .flat_map(|p| p.accounts.iter().map(|a| a.name.clone()))
            .collect();
        for name in names {
            let Some((_, new_acc)) = ns.cfg.find_account(&name) else {
                continue;
            };
            if new_acc.resolved_key.is_empty() {
                continue;
            }
            let old_key = old
                .find_account(&name)
                .map(|(_, a)| a.resolved_key.clone());
            let changed = match old_key {
                Some(k) => k != new_acc.resolved_key,
                None => true,
            };
            if !changed {
                continue;
            }
            let Some(snap) = ns.pool.account_snapshot(&name) else {
                continue;
            };
            if snap.get("state").and_then(|v| v.as_str()) != Some("disabled") {
                continue;
            }
            let reason = snap
                .get("disabled_reason")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if reason.contains("401") || reason.contains("密钥") {
                ns.pool.set_enabled(&name, true);
            }
        }
    }
    *shared.write().map_err(|_| "状态锁异常".to_string())? = ns.clone();
    Ok(ns)
}

fn config_error_response(err: impl std::fmt::Display) -> Response {
    api_error(
        Protocol::Responses,
        400,
        err.to_string(),
        "invalid_request_error",
        "invalid_config",
        &[],
    )
}

#[derive(Debug, Deserialize, Default)]
struct FetchModelsRequest {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    auth: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    proxy: Option<String>,
    #[serde(default)]
    models_url: Option<String>,
}

fn auth_kind_str(auth: &AuthKind) -> &'static str {
    match auth {
        AuthKind::Bearer => "bearer",
        AuthKind::XApiKey => "x-api-key",
        AuthKind::None => "none",
    }
}

async fn api_provider_fetch_models(
    State(shared): State<SharedState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 256 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    let req: FetchModelsRequest = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    let provider_name = req
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let existing = provider_name.and_then(|name| state.cfg.providers.get(name));
    let base_url = req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| existing.map(|p| p.url()))
        .unwrap_or_default();
    if base_url.is_empty() {
        return config_error_response("请先填写 Base URL");
    }
    let auth = req
        .auth
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .or_else(|| existing.map(|p| auth_kind_str(&p.auth).to_string()))
        .unwrap_or_else(|| "bearer".to_string());
    let req_headers: BTreeMap<String, String> = match req.headers {
        Some(map) => map,
        None => existing
            .map(|p| {
                p.headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default(),
    };
    let policy = match req
        .proxy
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "direct" => ProxyPolicy::Direct,
        "proxy" => ProxyPolicy::Proxy,
        "auto" => ProxyPolicy::Auto,
        _ => existing.and_then(|p| p.proxy).unwrap_or(ProxyPolicy::Auto),
    };

    let mut account_name = req
        .account
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut api_key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if api_key.is_none() {
        if let Some(prov) = existing {
            let acc = account_name
                .as_deref()
                .and_then(|name| prov.accounts.iter().find(|a| a.name == name))
                .or_else(|| prov.accounts.first());
            if let Some(acc) = acc {
                if !acc.resolved_key.is_empty() {
                    api_key = Some(acc.resolved_key.clone());
                }
                if account_name.is_none() {
                    account_name = Some(acc.name.clone());
                }
            }
        }
    }
    let account_label = account_name.unwrap_or_else(|| "account".to_string());
    let session_id = format!("tierbend-models-{}", uuid::Uuid::new_v4().simple());

    let fetch_headers = match crate::model_fetch::build_model_fetch_headers(
        api_key.as_deref().unwrap_or(""),
        &auth,
        &req_headers,
        &session_id,
        &account_label,
    ) {
        Ok(h) => h,
        Err(e) => return config_error_response(e),
    };
    let candidates = match crate::model_fetch::build_models_url_candidates(
        &base_url,
        false,
        req.models_url.as_deref(),
    ) {
        Ok(v) => v,
        Err(e) => return config_error_response(e),
    };

    let mut secrets: Vec<String> = Vec::new();
    if let Some(key) = api_key.as_deref().filter(|k| !k.is_empty()) {
        secrets.push(key.to_string());
    }
    for value in req_headers.values() {
        let rendered = value
            .replace("{session}", &session_id)
            .replace("{account}", &account_label);
        if !rendered.is_empty() {
            secrets.push(rendered);
        }
    }

    let mut current_path = match state.network.ensure_path(&base_url, policy).await {
        Ok(p) => p,
        Err(e) => return config_error_response(format!("网络路径不可用: {e}")),
    };
    if current_path.decision.kind == "unavailable" {
        return config_error_response(format!(
            "网络路径不可用: {}",
            current_path.decision.reason
        ));
    }

    let mut fallback_used = false;
    let mut last_err: Option<String> = None;
    let mut fetched: Option<Vec<crate::model_fetch::FetchedModel>> = None;
    let mut index = 0;
    while index < candidates.len() {
        let url = &candidates[index];
        let fut = current_path
            .client
            .get(url)
            .headers(fetch_headers.clone())
            .timeout(Duration::from_secs(15))
            .send();
        match tokio::time::timeout(Duration::from_secs(16), fut).await {
            Ok(Ok(resp)) => {
                state.network.note_success(&base_url, &current_path, policy);
                let status = resp.status();
                if status.is_success() {
                    let text = upstream::read_limited_text(resp, 1024 * 1024).await;
                    let value: Value = match serde_json::from_str(&text) {
                        Ok(v) => v,
                        Err(e) => {
                            return config_error_response(format!("模型列表响应不是合法 JSON: {e}"))
                        }
                    };
                    fetched = Some(crate::model_fetch::parse_models_response(&value, false));
                    break;
                }
                let body = upstream::read_limited_text(resp, 64 * 1024).await;
                let body = crate::model_fetch::redact_model_fetch_error_body(&body, &secrets);
                if matches!(status.as_u16(), 404 | 405) {
                    last_err = Some(format!("HTTP {}: {body}", status.as_u16()));
                    index += 1;
                    continue;
                }
                return config_error_response(format!(
                    "获取模型列表失败：HTTP {} {}",
                    status.as_u16(),
                    body
                ));
            }
            Ok(Err(e)) => {
                if !fallback_used {
                    if let Some(alt) = state
                        .network
                        .handle_path_failure(&base_url, &current_path, policy)
                        .await
                    {
                        current_path = alt;
                        fallback_used = true;
                        continue;
                    }
                }
                return config_error_response(format!("连接模型列表接口失败：{e}"));
            }
            Err(_) => return config_error_response("获取模型列表超时"),
        }
    }

    let Some(models) = fetched else {
        return config_error_response(format!(
            "所有候选地址均不可用：{}",
            last_err.unwrap_or_else(|| "无候选地址".to_string())
        ));
    };
    Json(json!({
        "ok": true,
        "models": models,
        "count": models.len(),
    }))
    .into_response()
}

async fn api_provider_create(
    State(shared): State<SharedState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    let mut edit: config_edit::ProviderEdit = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    edit.create_only = true;
    let provider_name = edit.name.trim().to_string();
    let before_names: Vec<String> = state
        .cfg
        .providers
        .get(&provider_name)
        .map(|p| p.accounts.iter().map(|a| a.name.clone()).collect())
        .unwrap_or_default();
    let existed = state.cfg.providers.contains_key(&provider_name);
    match config_edit::save_provider(&state.cfg, &edit) {
        Ok(cfg) => {
            let added_accounts: Vec<String> = cfg
                .providers
                .get(&provider_name)
                .map(|p| {
                    p.accounts
                        .iter()
                        .skip(before_names.len())
                        .map(|a| a.name.clone())
                        .collect()
                })
                .unwrap_or_default();
            match swap_state(&shared, cfg) {
                Ok(_) => Json(json!({
                    "ok": true,
                    "name": provider_name,
                    "appended": existed,
                    "added_accounts": added_accounts,
                }))
                .into_response(),
                Err(e) => config_error_response(format!("保存后重载失败: {e}")),
            }
        }
        Err(e) => config_error_response(e),
    }
}

async fn api_provider_save(
    State(shared): State<SharedState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    if !state.cfg.providers.contains_key(&name) {
        return api_error(
            Protocol::Responses,
            404,
            format!("未找到供应商: {name}"),
            "invalid_request_error",
            "provider_not_found",
            &[],
        );
    }
    let mut edit: config_edit::ProviderEdit = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    edit.name = name;
    edit.create_only = false;
    match config_edit::save_provider(&state.cfg, &edit) {
        Ok(cfg) => match swap_state(&shared, cfg) {
            Ok(_) => Json(json!({"ok": true, "name": edit.name})).into_response(),
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

async fn api_provider_delete(
    State(shared): State<SharedState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    match config_edit::delete_provider(&state.cfg, &name) {
        Ok(cfg) => match swap_state(&shared, cfg) {
            Ok(_) => Json(json!({"ok": true, "name": name})).into_response(),
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

async fn api_network_save(
    State(shared): State<SharedState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    let edit: config_edit::ProxyEdit = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    match config_edit::save_proxy_settings(&state.cfg, &edit) {
        Ok(cfg) => match swap_state(&shared, cfg) {
            Ok(ns) => {
                let s = &ns.cfg.network.proxy;
                Json(json!({
                    "ok": true,
                    "settings": {
                        "mode": format!("{:?}", s.mode).to_lowercase(),
                        "url": s.url,
                        "candidates": s.candidates,
                        "ports": s.ports,
                        "probe_url": s.probe_url,
                        "failure_probe_debounce_seconds": s.failure_probe_debounce_seconds,
                        "probe_timeout_seconds": s.probe_timeout_seconds,
                    }
                }))
                .into_response()
            }
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

async fn api_agents(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let host = if state.cfg.server.host == "0.0.0.0" || state.cfg.server.host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        state.cfg.server.host.clone()
    };
    let root = format!("http://{host}:{}", state.cfg.server.port);
    Json(json!({
        "base_url": format!("{root}/v1"),
        "root_url": root,
        "default_model": state.cfg.aggregation_default_model_name(None),
        "agents": state.agents.cards(),
        "aggregations": aggregations_json(&state.cfg, &state.pool),
        "claude_official_models": crate::agents::claude_official_models_ui(&state.cfg),
    }))
    .into_response()
}

async fn api_agent_config(
    State(shared): State<SharedState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                Protocol::Responses,
                400,
                "请求体过大",
                "invalid_request_error",
                "agent_config_too_large",
                &[],
            )
        }
    };
    let edit: crate::agents::AgentConfigEdit = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return api_error(
                Protocol::Responses,
                400,
                format!("配置 JSON 不合法: {e}"),
                "invalid_request_error",
                "agent_config_invalid_json",
                &[],
            )
        }
    };
    match state.agents.configure(&state.cfg, &id, &edit) {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_error(
            Protocol::Responses,
            400,
            e,
            "invalid_request_error",
            "agent_config_failed",
            &[],
        ),
    }
}

async fn api_agent_enable(
    State(shared): State<SharedState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = axum::body::to_bytes(body, 256 * 1024).await.unwrap_or_default();
    let req: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
    };
    let model: Option<String> = req
        .get("model")
        .and_then(|m| m.as_str())
        .map(|s| s.trim().to_string());
    let aggregation: Option<String> = req
        .get("aggregation")
        .and_then(|a| a.as_str())
        .map(|s| s.trim().to_string());
    let confirm = req.get("confirm").and_then(|v| v.as_bool()) == Some(true);
    if !confirm {
        return match state.agents.preview_with_aggregation(&state.cfg, &id, model.as_deref(), aggregation.as_deref()) {
            Ok(v) => Json(v).into_response(),
            Err(e) => api_error(
                Protocol::Responses,
                400,
                e,
                "invalid_request_error",
                "agent_preview_failed",
                &[],
            ),
        };
    }
    match state.agents.enable_with_aggregation(&state.cfg, &id, model.as_deref(), aggregation.as_deref()) {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_error(Protocol::Responses, 400, e, "invalid_request_error", "agent_inject_failed", &[]),
    }
}

async fn api_agent_disable(
    State(shared): State<SharedState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = axum::body::to_bytes(body, 256 * 1024).await.unwrap_or_default();
    let req: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
    };
    let confirm = req.get("confirm").and_then(|v| v.as_bool()) == Some(true);
    if !confirm {
        return Json(state.agents.preview_disable(&id)).into_response();
    }
    let force = req.get("force").and_then(|v| v.as_bool()) == Some(true);
    match state.agents.disable_with(&id, force) {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_error(
            Protocol::Responses,
            409,
            e,
            "invalid_request_error",
            "agent_restore_conflict",
            &[],
        ),
    }
}

fn aggregation_readiness(
    cfg: &Config,
    enabled: &HashSet<String>,
    id: Option<&str>,
) -> (usize, Vec<String>) {
    let allowed: HashSet<String> = cfg
        .aggregation_accounts(id)
        .into_iter()
        .filter(|name| enabled.contains(name))
        .collect();
    let mut routed = HashSet::new();
    let models = cfg
        .aggregation_models_external(id)
        .into_iter()
        .filter(|model| {
            let resolved = cfg.resolve_model_name(model, id);
            let Some(route) = cfg.route_for_aggregation(&resolved, id) else {
                return false;
            };
            let mut found = false;
            for target in &route.targets {
                if let Some(provider) = cfg.providers.get(&target.provider) {
                    for account in &provider.accounts {
                        if allowed.contains(&account.name) {
                            routed.insert(account.name.clone());
                            found = true;
                        }
                    }
                }
            }
            found
        })
        .collect();
    (routed.len(), models)
}

fn aggregations_json(cfg: &Config, pool: &Pool) -> Vec<Value> {
    let enabled = pool.enabled_account_names();
    let (enabled_count, enabled_models) = aggregation_readiness(cfg, &enabled, None);
    let mut items = Vec::new();
    let all_providers: Vec<String> = cfg.providers.keys().cloned().collect();
    items.push(json!({
        "id": "all",
        "name": "全部供应商",
        "builtin": true,
        "providers": all_providers,
        "accounts": {},
        "account_count": cfg.aggregation_accounts(None).len(),
        "enabled_account_count": enabled_count,
        "enabled_models": enabled_models,
        "models": cfg.aggregation_models_external(None),
        "default_model": cfg.aggregation_default_model_name(None),
    }));
    for (id, agg) in &cfg.aggregations {
        let (enabled_count, enabled_models) = aggregation_readiness(cfg, &enabled, Some(id));
        items.push(json!({
            "id": id,
            "name": agg.name,
            "builtin": false,
            "providers": agg.providers,
            "accounts": agg.accounts,
            "account_count": cfg.aggregation_accounts(Some(id)).len(),
            "enabled_account_count": enabled_count,
            "enabled_models": enabled_models,
            "models": cfg.aggregation_models_external(Some(id)),
            "default_model": cfg.aggregation_default_model_name(Some(id)),
        }));
    }
    items
}

async fn api_aggregations(State(shared): State<SharedState>, headers: HeaderMap) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let providers: Vec<Value> = state
        .cfg
        .providers
        .values()
        .map(|p| {
            json!({
                "name": p.name,
                "preset": p.preset,
                "wire": p.wire.as_str(),
                "auth": match p.auth {
                    crate::config::AuthKind::Bearer => "bearer",
                    crate::config::AuthKind::XApiKey => "x-api-key",
                    crate::config::AuthKind::None => "none",
                },
                "account_count": p.accounts.len(),
                "accounts": p.accounts.iter().map(|a| a.name.clone()).collect::<Vec<_>>(),
            })
        })
        .collect();
    Json(json!({
        "aggregations": aggregations_json(&state.cfg, &state.pool),
        "providers": providers,
    }))
    .into_response()
}

async fn api_aggregation_create(
    State(shared): State<SharedState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 256 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    let edit: config_edit::AggregationEdit = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    match config_edit::save_aggregation(&state.cfg, None, &edit) {
        Ok((cfg, id)) => match swap_state(&shared, cfg) {
            Ok(_) => Json(json!({"ok": true, "id": id})).into_response(),
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

async fn api_aggregation_save(
    State(shared): State<SharedState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 256 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    let edit: config_edit::AggregationEdit = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    match config_edit::save_aggregation(&state.cfg, Some(&id), &edit) {
        Ok((cfg, id)) => match swap_state(&shared, cfg) {
            Ok(_) => Json(json!({"ok": true, "id": id})).into_response(),
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

async fn api_aggregation_default_name(
    State(shared): State<SharedState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    let req: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("");
    match config_edit::save_aggregation_default_name(&state.cfg, &id, name) {
        Ok(cfg) => match swap_state(&shared, cfg) {
            Ok(_) => Json(json!({"ok": true, "id": id, "name": name.trim()})).into_response(),
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

async fn api_aggregation_delete(
    State(shared): State<SharedState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    match config_edit::delete_aggregation(&state.cfg, &id) {
        Ok(cfg) => match swap_state(&shared, cfg) {
            Ok(_) => Json(json!({"ok": true, "id": id})).into_response(),
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

async fn api_maintenance_prune(
    State(shared): State<SharedState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = axum::body::to_bytes(body, 64 * 1024).await.unwrap_or_default();
    let req: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))
    };
    let keep_days = req
        .get("keep_days")
        .and_then(|v| v.as_i64())
        .unwrap_or(state.cfg.server.log_retention_days);
    if keep_days <= 0 {
        return api_error(
            Protocol::Responses,
            400,
            "keep_days 必须大于 0",
            "invalid_request_error",
            "invalid_keep_days",
            &[],
        );
    }
    let deleted = state.store.prune_requests(keep_days);
    Json(json!({"ok": true, "keep_days": keep_days, "deleted": deleted})).into_response()
}

async fn api_pricing_save(
    State(shared): State<SharedState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 256 * 1024).await {
        Ok(b) => b,
        Err(_) => return config_error_response("请求体过大"),
    };
    let edit: config_edit::PricingEdit = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return config_error_response(format!("JSON 不合法: {e}")),
    };
    match config_edit::save_pricing(&state.cfg, &edit) {
        Ok(cfg) => match swap_state(&shared, cfg) {
            Ok(ns) => Json(json!({
                "ok": true,
                "pricing_unit": ns.cfg.pricing.unit,
                "pricing_currency": ns.cfg.pricing.currency,
                "pricing_currency_symbol": ns.cfg.pricing.currency_symbol,
                "pricing_default": ns.cfg.pricing.default,
                "pricing_models": ns.cfg.pricing.models,
            }))
            .into_response(),
            Err(e) => config_error_response(format!("保存后重载失败: {e}")),
        },
        Err(e) => config_error_response(e),
    }
}

async fn api_account_enable(
    State(shared): State<SharedState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let ok = state.pool.set_enabled(&name, true);
    Json(json!({"ok": ok, "account": state.pool.account_snapshot(&name)})).into_response()
}

async fn api_account_disable(
    State(shared): State<SharedState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let ok = state.pool.set_enabled(&name, false);
    Json(json!({"ok": ok, "account": state.pool.account_snapshot(&name)})).into_response()
}

async fn api_account_clear_cooldown(
    State(shared): State<SharedState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let ok = state.pool.clear_cooldown(&name);
    Json(json!({"ok": ok, "account": state.pool.account_snapshot(&name)})).into_response()
}

#[derive(Debug, Deserialize)]
struct ObserveBody {
    account: String,
    used: f64,
}

async fn api_quota_observe(
    State(shared): State<SharedState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return api_error(Protocol::Responses, 413, "请求体过大", "invalid_request_error", "payload_too_large", &[]),
    };
    let parsed: ObserveBody = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return api_error(
                Protocol::Responses,
                400,
                format!("JSON 不合法: {e}"),
                "invalid_request_error",
                "invalid_json",
                &[],
            )
        }
    };
    let Some((_, account)) = state.cfg.find_account(&parsed.account) else {
        return api_error(
            Protocol::Responses,
            404,
            format!("未找到账号: {}", parsed.account),
            "invalid_request_error",
            "account_not_found",
            &[],
        );
    };
    let Some(q) = account.quota.as_ref() else {
        return api_error(
            Protocol::Responses,
            400,
            format!("账号 {} 没有配置 quota，属于免费/未计量通道", parsed.account),
            "invalid_request_error",
            "account_unmetered",
            &[],
        );
    };
    if !parsed.used.is_finite() || parsed.used < 0.0 {
        return api_error(Protocol::Responses, 400, "used 必须是非负数", "invalid_request_error", "invalid_used", &[]);
    }
    let now = now_ts();
    let (start, end) = crate::runtime::quota_cycle(q, now);
    let cutoff = (now - q.settle_seconds.max(0)).max(start);
    let weighted_snapshot = state
        .store
        .weighted_units_between(&parsed.account, start, cutoff.saturating_add(1));
    if weighted_snapshot <= 1e-12 {
        return api_error(
            Protocol::Responses,
            400,
            "当前周期还没有足够计量用量，无法校准（先让请求经过代理或检查 settle_seconds）",
            "invalid_request_error",
            "insufficient_usage",
            &[],
        );
    }
    let cal = state.store.add_quota_observation(
        &parsed.account,
        now,
        parsed.used,
        weighted_snapshot,
        start,
        end,
    );
    Json(json!({
        "ok": true,
        "calibration": cal,
        "quota": state.pool.quota_snapshot(&parsed.account),
    }))
    .into_response()
}

async fn api_quota_reset(
    State(shared): State<SharedState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let state = snapshot(&shared);
    if let Some(resp) = api_auth_guard(&state, &headers).await {
        return resp;
    }
    state.store.reset_calibration(&name);
    Json(json!({"ok": true, "account": name, "quota": state.pool.quota_snapshot(&name)}))
        .into_response()
}

#[cfg(test)]
mod subagent_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_codex_subagent_header_and_claude_markers() {
        let empty = HashMap::new();
        assert!(!detect_subagent_request(&empty, &json!({"messages": []})));

        let mut h = HashMap::new();
        h.insert("x-openai-subagent".to_string(), "1".to_string());
        assert!(detect_subagent_request(&h, &json!({})));

        let mut h = HashMap::new();
        h.insert("x-openai-subagent".to_string(), "0".to_string());
        assert!(!detect_subagent_request(&h, &json!({})));

        let mut h = HashMap::new();
        h.insert("x-pool-subagent".to_string(), "true".to_string());
        assert!(detect_subagent_request(&h, &json!({})));

        assert!(detect_subagent_request(
            &empty,
            &json!({"system": [{"type":"text","text":"<system-reminder>{\"__SUBAGENT_MARKER__\":{}}</system-reminder>"}]})
        ));
        assert!(detect_subagent_request(
            &empty,
            &json!({"messages": [{"role":"user","content":[{"type":"text","text":"__SUBAGENT_MARKER__"}]}]})
        ));
        assert!(detect_subagent_request(
            &empty,
            &json!({"metadata": {"user_id": "parent_agent_explore"}})
        ));
        assert!(!detect_subagent_request(
            &empty,
            &json!({"metadata": {"user_id": "normal-user"}, "messages": [{"role":"user","content":"hello"}]})
        ));
    }

    #[test]
    fn infer_app_distinguishes_claude_code_and_desktop() {
        let payload = json!({});
        let mut h = HashMap::new();
        h.insert(
            "user-agent".to_string(),
            "claude-cli/2.1.352 (external, cli)".to_string(),
        );
        h.insert("x-app".to_string(), "cli".to_string());
        assert_eq!(infer_app(&h, &payload, Protocol::Anthropic), "Claude Code");

        let mut h = HashMap::new();
        h.insert(
            "user-agent".to_string(),
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/128 Electron/32 Claude/1.2.3".to_string(),
        );
        assert_eq!(infer_app(&h, &payload, Protocol::Anthropic), "Claude Desktop");

        let mut h = HashMap::new();
        h.insert("user-agent".to_string(), "claude-desktop/1.0".to_string());
        assert_eq!(infer_app(&h, &payload, Protocol::Anthropic), "Claude Desktop");

        let mut h = HashMap::new();
        h.insert("user-agent".to_string(), "curl/8.0".to_string());
        assert_eq!(infer_app(&h, &payload, Protocol::Anthropic), "Anthropic");
    }
}
