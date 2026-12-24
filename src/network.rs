//! 出站网络路径管理：全局代理状态机 + 供应商独立路径判断。
//!
//! 规则：
//! - 全局代理状态只有事件驱动转换：启动/配置变更/手动检测探测一次；代理可用后不再定时探测，
//!   直到经代理的真实请求出现路径级失败，才做一次单飞确认探测；确认失败才置为不可用。
//! - 代理不可用时请求走直连；直连失败时再对代理做一次探测（带失败去抖，避免重试风暴）。
//! - 每个供应商/端点有独立的路径判断：显式 `direct` / `proxy` / `auto` 策略 + 已验证路径记忆。
//! - 业务错误（400/401/404/429 等）不影响代理状态，也不触发路径重试。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use reqwest::{Client, Proxy, Url};
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::{AccountConfig, NetworkMode, ProxyPolicy, ProxySettings, ProviderConfig};

pub const DEFAULT_UA: &str = "codex_cli_rs/0.55.0 (Windows 11; x86_64) codex_shell";
/// 默认探测目标：经代理发起真实 HTTPS 请求，只验证代理能否正常转发流量；可在配置中覆盖。
pub const DEFAULT_PROBE_URL: &str = "https://www.gstatic.com/generate_204";

#[derive(Debug, Clone, Serialize)]
pub struct PathDecision {
    pub kind: String, // direct | proxy | unavailable
    pub proxy_url: Option<String>,
    pub reason: String,
    pub checked_at: f64,
}

impl PathDecision {
    pub fn label(&self) -> String {
        if self.kind == "proxy" {
            format!("proxy:{}", self.proxy_url.clone().unwrap_or_default())
        } else {
            self.kind.clone()
        }
    }
}

#[derive(Clone)]
pub struct ResolvedPath {
    pub decision: PathDecision,
    pub client: Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyStateKind {
    Disabled,
    Unknown,
    Checking,
    Up,
    Down,
}

impl ProxyStateKind {
    fn as_str(self) -> &'static str {
        match self {
            ProxyStateKind::Disabled => "disabled",
            ProxyStateKind::Unknown => "unknown",
            ProxyStateKind::Checking => "checking",
            ProxyStateKind::Up => "up",
            ProxyStateKind::Down => "down",
        }
    }
}

#[derive(Debug, Clone)]
struct GlobalProxy {
    kind: ProxyStateKind,
    active_url: Option<String>,
    since: f64,
    checked_at: Option<f64>,
    reason: String,
    last_trigger: String,
    /// 最近一次探测完成时间（用于失败触发的自动探测去抖；手动检测不受限）。
    last_probe_at: Option<Instant>,
}

#[derive(Clone)]
struct GlobalSnapshot {
    kind: ProxyStateKind,
    active_url: Option<String>,
    reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathKind {
    Direct,
    Proxy,
}

impl PathKind {
    fn as_str(self) -> &'static str {
        match self {
            PathKind::Direct => "direct",
            PathKind::Proxy => "proxy",
        }
    }
}

#[derive(Debug, Clone)]
struct ProviderHint {
    path: PathKind,
    reason: String,
    updated_at: f64,
}

pub struct NetworkManager {
    settings: ProxySettings,
    clients: Mutex<HashMap<Option<String>, Client>>,
    global: Mutex<GlobalProxy>,
    probe_lock: tokio::sync::Mutex<()>,
    probe_seq: AtomicU64,
    hints: Mutex<HashMap<String, ProviderHint>>,
}

pub fn effective_proxy_policy(provider: &ProviderConfig, account: &AccountConfig) -> ProxyPolicy {
    account
        .proxy
        .or(provider.proxy)
        .unwrap_or(ProxyPolicy::Auto)
}

fn normalize_proxy_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains("://") {
        Some(s.to_string())
    } else {
        Some(format!("http://{s}"))
    }
}

fn env_proxy() -> Vec<String> {
    let mut out = Vec::new();
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(v) = std::env::var(key) {
            if let Some(u) = normalize_proxy_url(&v) {
                out.push(u);
            }
        }
    }
    out
}

/// 按全局模式与配置汇总候选代理（保序去重）。
pub fn candidates(settings: &ProxySettings) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        if let Some(u) = normalize_proxy_url(raw) {
            if !list.contains(&u) {
                list.push(u);
            }
        }
    };
    if let Some(url) = settings.url.as_deref() {
        push(url);
    }
    for c in &settings.candidates {
        push(c);
    }
    if settings.mode == NetworkMode::Auto {
        for c in env_proxy() {
            push(&c);
        }
        for port in &settings.ports {
            push(&format!("http://127.0.0.1:{port}"));
        }
    }
    list
}

fn is_loopback(base_url: &str) -> bool {
    let Ok(url) = Url::parse(base_url) else {
        return false;
    };
    match url.host_str() {
        Some(h) => h == "localhost" || h == "127.0.0.1" || h == "::1" || h == "[::1]",
        None => false,
    }
}

fn build_direct_client(connect_timeout: Duration) -> anyhow::Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .connect_timeout(connect_timeout)
        .user_agent(DEFAULT_UA)
        .build()?)
}

fn build_proxy_client(proxy_url: &str, connect_timeout: Duration) -> anyhow::Result<Client> {
    let proxy = Proxy::all(proxy_url)?;
    Ok(Client::builder()
        .no_proxy()
        .proxy(proxy)
        .connect_timeout(connect_timeout)
        .user_agent(DEFAULT_UA)
        .build()?)
}

async fn probe_ok(client: &Client, base_url: &str, timeout: Duration) -> bool {
    let fut = async {
        match client
            .get(base_url)
            .header("user-agent", DEFAULT_UA)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status == 407 {
                    return false;
                }
                if status == 403 {
                    if let Ok(bytes) = resp.bytes().await {
                        let s =
                            String::from_utf8_lossy(&bytes[..bytes.len().min(65536)]).to_lowercase();
                        if s.contains("just a moment")
                            || s.contains("attention required")
                            || s.contains("browser_signature_banned")
                            || s.contains("error 1010")
                            || s.contains("cf-chl")
                        {
                            return false;
                        }
                    }
                }
                true
            }
            Err(_) => false,
        }
    };
    tokio::time::timeout(timeout, fut).await.unwrap_or(false)
}

impl NetworkManager {
    pub fn new(settings: ProxySettings) -> Self {
        let (kind, reason) = match settings.mode {
            NetworkMode::Off => (ProxyStateKind::Disabled, "代理已关闭".to_string()),
            _ => (ProxyStateKind::Unknown, "尚未检测".to_string()),
        };
        Self {
            settings,
            clients: Mutex::new(HashMap::new()),
            global: Mutex::new(GlobalProxy {
                kind,
                active_url: None,
                since: crate::store::now_f64(),
                checked_at: None,
                reason,
                last_trigger: String::new(),
                last_probe_at: None,
            }),
            probe_lock: tokio::sync::Mutex::new(()),
            probe_seq: AtomicU64::new(0),
            hints: Mutex::new(HashMap::new()),
        }
    }

    pub fn settings(&self) -> &ProxySettings {
        &self.settings
    }

    /// 启动时后台做一次代理探测（若已有运行时且状态仍为未知）。
    pub fn spawn_initial_probe(self: &Arc<Self>) {
        if self.settings.mode == NetworkMode::Off {
            return;
        }
        if self.current_global().kind != ProxyStateKind::Unknown {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let _ = this.ensure_global_ready().await;
        });
    }

    fn client_for(&self, proxy_url: Option<&str>) -> anyhow::Result<Client> {
        let key = proxy_url.map(|s| s.to_string());
        if let Some(c) = self.clients.lock().unwrap().get(&key).cloned() {
            return Ok(c);
        }
        let client = match proxy_url {
            Some(url) => build_proxy_client(url, Duration::from_secs(10))?,
            None => build_direct_client(Duration::from_secs(10))?,
        };
        self.clients
            .lock()
            .unwrap()
            .insert(key, client.clone());
        Ok(client)
    }

    fn current_global(&self) -> GlobalSnapshot {
        let g = self.global.lock().unwrap();
        GlobalSnapshot {
            kind: g.kind,
            active_url: g.active_url.clone(),
            reason: g.reason.clone(),
        }
    }

    fn direct_path(&self, reason: &str) -> anyhow::Result<ResolvedPath> {
        let client = self.client_for(None)?;
        Ok(ResolvedPath {
            decision: PathDecision {
                kind: "direct".into(),
                proxy_url: None,
                reason: reason.into(),
                checked_at: crate::store::now_f64(),
            },
            client,
        })
    }

    fn proxy_path(&self, url: &str, reason: &str) -> anyhow::Result<ResolvedPath> {
        let client = self.client_for(Some(url))?;
        Ok(ResolvedPath {
            decision: PathDecision {
                kind: "proxy".into(),
                proxy_url: Some(url.to_string()),
                reason: reason.into(),
                checked_at: crate::store::now_f64(),
            },
            client,
        })
    }

    fn provider_hint(&self, base_url: &str) -> Option<PathKind> {
        self.hints
            .lock()
            .unwrap()
            .get(base_url)
            .map(|h| h.path)
    }

    fn set_hint(&self, base_url: &str, path: PathKind, reason: &str) {
        self.hints.lock().unwrap().insert(
            base_url.to_string(),
            ProviderHint {
                path,
                reason: reason.to_string(),
                updated_at: crate::store::now_f64(),
            },
        );
    }

    fn clear_hint(&self, base_url: &str) {
        self.hints.lock().unwrap().remove(base_url);
    }

    pub fn hint_path(&self, base_url: &str) -> Option<String> {
        self.provider_hint(base_url).map(|p| p.as_str().to_string())
    }

    fn probe_target(&self) -> String {
        self.settings
            .probe_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_PROBE_URL)
            .to_string()
    }

    fn debounce_active(&self, g: &GlobalProxy) -> bool {
        let secs = self.settings.failure_probe_debounce_seconds;
        if secs == 0 {
            return false;
        }
        if matches!(g.kind, ProxyStateKind::Unknown | ProxyStateKind::Checking) {
            return false;
        }
        g.last_probe_at
            .map(|t| t.elapsed() < Duration::from_secs(secs))
            .unwrap_or(false)
    }

    async fn perform_probe_locked(&self, trigger: &str) -> GlobalSnapshot {
        {
            let mut g = self.global.lock().unwrap();
            g.kind = ProxyStateKind::Checking;
            g.reason = "正在检测代理".into();
            g.last_trigger = trigger.to_string();
        }
        let timeout =
            Duration::from_secs_f64(self.settings.probe_timeout_seconds.max(0.2));
        let target = self.probe_target();
        let list = candidates(&self.settings);
        let mut found: Option<String> = None;
        let mut reason = String::new();
        if list.is_empty() {
            reason = "未配置本地代理地址".into();
        } else {
            let mut futs = Vec::new();
            for url in list.clone() {
                let target = target.clone();
                futs.push(async move {
                    match build_proxy_client(&url, Duration::from_secs(3)) {
                        Ok(client) => probe_ok(&client, &target, timeout).await,
                        Err(_) => false,
                    }
                });
            }
            let results = join_all(futs).await;
            if let Some((url, _)) = list
                .into_iter()
                .zip(results)
                .find(|(_, ok)| *ok)
            {
                found = Some(url);
            } else {
                reason = "代理探测未通过".to_string();
            }
        }
        let now = crate::store::now_f64();
        let snap = {
            let mut g = self.global.lock().unwrap();
            g.checked_at = Some(now);
            g.last_probe_at = Some(Instant::now());
            g.last_trigger = trigger.to_string();
            match found {
                Some(url) => {
                    if g.kind != ProxyStateKind::Up || g.active_url.as_deref() != Some(url.as_str())
                    {
                        g.since = now;
                    }
                    g.kind = ProxyStateKind::Up;
                    g.active_url = Some(url.clone());
                    g.reason = format!("代理可用：{url}");
                }
                None => {
                    if g.kind != ProxyStateKind::Down {
                        g.since = now;
                    }
                    g.kind = ProxyStateKind::Down;
                    g.active_url = None;
                    g.reason = reason;
                }
            }
            GlobalSnapshot {
                kind: g.kind,
                active_url: g.active_url.clone(),
                reason: g.reason.clone(),
            }
        };
        self.probe_seq.fetch_add(1, Ordering::SeqCst);
        snap
    }

    /// 自动探测：遵守失败去抖，同一时刻仅一个探测在途；若等待期间已有其他探测完成，直接复用其结果。
    async fn probe_automatically(&self, trigger: &str) -> GlobalSnapshot {
        let g = self.current_global();
        if g.kind == ProxyStateKind::Disabled {
            return g;
        }
        {
            let raw = self.global.lock().unwrap();
            if self.debounce_active(&raw) {
                return g;
            }
        }
        let start_seq = self.probe_seq.load(Ordering::SeqCst);
        let _guard = self.probe_lock.lock().await;
        if self.probe_seq.load(Ordering::SeqCst) != start_seq {
            return self.current_global();
        }
        {
            let raw = self.global.lock().unwrap();
            if raw.kind == ProxyStateKind::Disabled || self.debounce_active(&raw) {
                return GlobalSnapshot {
                    kind: raw.kind,
                    active_url: raw.active_url.clone(),
                    reason: raw.reason.clone(),
                };
            }
        }
        self.perform_probe_locked(trigger).await
    }

    /// 代理策略/供应商需要代理时的首次状态保证：未知或检测中则等待/触发一次探测。
    async fn ensure_global_ready(&self) -> GlobalSnapshot {
        let g = self.current_global();
        match g.kind {
            ProxyStateKind::Up | ProxyStateKind::Down | ProxyStateKind::Disabled => g,
            ProxyStateKind::Unknown | ProxyStateKind::Checking => {
                self.probe_automatically("首次检测").await
            }
        }
    }

    /// 手动立即检测（不受失败去抖限制）。
    pub async fn probe_now(&self) -> Value {
        let kind = self.current_global().kind;
        if kind != ProxyStateKind::Disabled {
            let _guard = self.probe_lock.lock().await;
            self.perform_probe_locked("手动检测").await;
        }
        self.snapshot()
    }

    /// 解析某个供应商端点当前应走的网络路径。
    /// 显式 direct 永远直连；显式 proxy 在代理不可用时回退直连；auto 直连优先，失败后学习代理。
    pub async fn ensure_path(
        &self,
        base_url: &str,
        policy: ProxyPolicy,
    ) -> anyhow::Result<ResolvedPath> {
        if is_loopback(base_url) {
            return self.direct_path("本机/回环端点直连");
        }
        match policy {
            ProxyPolicy::Direct => self.direct_path("直连策略"),
            ProxyPolicy::Proxy => {
                if self.provider_hint(base_url) == Some(PathKind::Direct) {
                    return self.direct_path("该供应商已验证直连可用");
                }
                if self.settings.mode == NetworkMode::Off {
                    return self.direct_path("代理已关闭，回退直连");
                }
                let g = self.ensure_global_ready().await;
                if g.kind == ProxyStateKind::Up {
                    if let Some(url) = g.active_url.as_deref() {
                        return self.proxy_path(url, "代理可用（优先代理）");
                    }
                }
                self.direct_path(&format!("代理不可用，回退直连：{}", g.reason))
            }
            ProxyPolicy::Auto => {
                if self.settings.mode == NetworkMode::Off {
                    return self.direct_path("代理已关闭，直连");
                }
                match self.provider_hint(base_url) {
                    Some(PathKind::Proxy) => {
                        let g = self.ensure_global_ready().await;
                        if g.kind == ProxyStateKind::Up {
                            if let Some(url) = g.active_url.as_deref() {
                                return self.proxy_path(url, "该供应商已验证走代理");
                            }
                        }
                        self.direct_path(&format!("代理不可用，回退直连：{}", g.reason))
                    }
                    Some(PathKind::Direct) | None => self.direct_path("自动模式直连优先"),
                }
            }
        }
    }

    /// 兼容旧调用：等价于官方转发的「优先代理（不可用时直连）」策略。
    pub async fn ensure_proxy_preferred_path(
        &self,
        base_url: &str,
    ) -> anyhow::Result<ResolvedPath> {
        self.ensure_path(base_url, ProxyPolicy::Proxy).await
    }

    /// 请求在响应字节输出前发生路径级失败时调用：更新全局/供应商状态，并返回可供本请求重试一次的备用路径。
    pub async fn handle_path_failure(
        &self,
        base_url: &str,
        failed: &ResolvedPath,
        policy: ProxyPolicy,
    ) -> Option<ResolvedPath> {
        if is_loopback(base_url) {
            return None;
        }
        let was_proxy = failed.decision.kind == "proxy";
        if was_proxy {
            // 经代理的真实请求失败：做一次确认探测（单飞 + 去抖）；确认失败才把全局状态置为不可用。
            let _ = self.probe_automatically("代理请求失败确认").await;
            // 本次请求回退直连重试一次（业务响应尚未输出）。
            return self.direct_path("代理路径失败，回退直连重试").ok();
        }
        if policy == ProxyPolicy::Direct {
            return None;
        }
        let g = self.current_global();
        let kind = match g.kind {
            ProxyStateKind::Disabled | ProxyStateKind::Up => g.kind,
            ProxyStateKind::Down | ProxyStateKind::Unknown | ProxyStateKind::Checking => {
                self.probe_automatically("直连失败探测代理").await.kind
            }
        };
        if kind == ProxyStateKind::Up {
            let g = self.current_global();
            if let Some(url) = g.active_url.as_deref() {
                return self.proxy_path(url, "直连不可用，改走代理重试").ok();
            }
        }
        None
    }

    /// 收到 HTTP 响应（包括业务错误）说明路径本身可用，按策略记录供应商级路径偏好。
    pub fn note_success(&self, base_url: &str, path: &ResolvedPath, policy: ProxyPolicy) {
        if is_loopback(base_url) {
            return;
        }
        let used_proxy = path.decision.kind == "proxy";
        match policy {
            ProxyPolicy::Direct => {}
            ProxyPolicy::Auto => {
                if used_proxy {
                    self.set_hint(base_url, PathKind::Proxy, "直连失败后经代理成功");
                } else {
                    self.set_hint(base_url, PathKind::Direct, "直连成功");
                }
            }
            ProxyPolicy::Proxy => {
                if used_proxy {
                    self.clear_hint(base_url);
                } else if self.current_global().kind == ProxyStateKind::Up {
                    // 全局代理正常但这家走代理失败、直连成功：记为该供应商独立的直连偏好。
                    self.set_hint(base_url, PathKind::Direct, "代理正常但该供应商直连成功");
                }
            }
        }
    }

    /// 流式响应中途失败无法重放，只更新状态供后续请求使用。
    pub async fn notify_stream_failure(
        &self,
        base_url: &str,
        was_proxy: bool,
        policy: ProxyPolicy,
    ) {
        if is_loopback(base_url) {
            return;
        }
        if was_proxy {
            let _ = self.probe_automatically("流式请求中断确认").await;
        } else if policy != ProxyPolicy::Direct {
            let g = self.current_global();
            if g.kind == ProxyStateKind::Up {
                if policy == ProxyPolicy::Auto {
                    self.set_hint(base_url, PathKind::Proxy, "直连流式请求中断，后续优先代理");
                }
            } else if g.kind != ProxyStateKind::Disabled {
                let _ = self.probe_automatically("直连流式请求中断").await;
            }
        }
    }

    /// 全局代理状态与供应商路径记忆快照（供 API / UI 展示）。
    pub fn snapshot(&self) -> Value {
        let g = self.global.lock().unwrap();
        let mut providers: Vec<Value> = self
            .hints
            .lock()
            .unwrap()
            .iter()
            .map(|(base, h)| {
                json!({
                    "base_url": base,
                    "path": h.path.as_str(),
                    "learned": true,
                    "reason": h.reason,
                    "updated_at": h.updated_at,
                })
            })
            .collect();
        providers.sort_by(|a, b| {
            a["base_url"]
                .as_str()
                .unwrap_or("")
                .cmp(b["base_url"].as_str().unwrap_or(""))
        });
        json!({
            "global": {
                "state": g.kind.as_str(),
                "active_url": g.active_url,
                "since": g.since,
                "checked_at": g.checked_at,
                "reason": g.reason,
                "last_trigger": g.last_trigger,
            },
            "provider_routes": providers,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(mode: NetworkMode) -> ProxySettings {
        ProxySettings {
            mode,
            url: None,
            candidates: vec![],
            ports: vec![7890],
            probe_url: None,
            failure_probe_debounce_seconds: 5,
            probe_timeout_seconds: 2.5,
        }
    }

    #[test]
    fn candidates_manual_only_includes_configured() {
        let s = settings(NetworkMode::Manual);
        assert!(candidates(&s).is_empty());
    }

    #[test]
    fn candidates_auto_includes_ports() {
        let s = settings(NetworkMode::Auto);
        assert!(candidates(&s).iter().any(|u| u.contains(":7890")));
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback("http://127.0.0.1:9000/v1"));
        assert!(is_loopback("http://localhost:9000"));
        assert!(!is_loopback("https://api.openai.com/v1"));
    }

    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct ToggleProxy {
        url: String,
        /// 0 = reject with 407（模拟代理未启动/不可用），1 = 200 OK
        mode: Arc<std::sync::atomic::AtomicU8>,
        hits: Arc<std::sync::atomic::AtomicUsize>,
    }

    async fn spawn_toggle_proxy() -> ToggleProxy {
        use std::sync::atomic::{AtomicU8, AtomicUsize};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mode = Arc::new(AtomicU8::new(1));
        let hits = Arc::new(AtomicUsize::new(0));
        let mode_task = Arc::clone(&mode);
        let hits_task = Arc::clone(&hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let mode = mode_task.load(Ordering::SeqCst);
                hits_task.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let resp: &[u8] = if mode == 1 {
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                    } else {
                        b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    };
                    let _ = s.write_all(resp).await;
                });
            }
        });
        ToggleProxy {
            url: format!("http://127.0.0.1:{port}"),
            mode,
            hits,
        }
    }

    fn test_settings(proxy_url: String) -> ProxySettings {
        ProxySettings {
            mode: NetworkMode::Manual,
            url: Some(proxy_url),
            candidates: vec![],
            ports: vec![],
            probe_url: Some("http://probe.tierbend.invalid/health".into()),
            failure_probe_debounce_seconds: 0,
            probe_timeout_seconds: 0.5,
        }
    }

    #[tokio::test]
    async fn proxy_preferred_path_uses_configured_proxy_without_periodic_probe() {
        let proxy = spawn_toggle_proxy().await;
        let nm = NetworkManager::new(test_settings(proxy.url.clone()));
        let base = "http://192.0.2.10:9/v1";
        for _ in 0..4 {
            let path = nm.ensure_path(base, ProxyPolicy::Proxy).await.unwrap();
            assert_eq!(path.decision.kind, "proxy", "{:?}", path.decision);
            assert_eq!(path.decision.proxy_url.as_deref(), Some(proxy.url.as_str()));
        }
        assert_eq!(
            proxy.hits.load(Ordering::SeqCst),
            1,
            "启动探测一次后，代理可用期间不再周期或逐请求探测"
        );
    }

    #[tokio::test]
    async fn proxy_failure_confirms_once_then_degrades_to_direct() {
        let proxy = spawn_toggle_proxy().await;
        let nm = NetworkManager::new(test_settings(proxy.url.clone()));
        let base = "http://192.0.2.10:9/v1";
        let path = nm.ensure_path(base, ProxyPolicy::Proxy).await.unwrap();
        assert_eq!(path.decision.kind, "proxy");
        assert_eq!(proxy.hits.load(Ordering::SeqCst), 1);

        // 代理中途失效：路径失败触发一次确认探测，确认失败后全局置为不可用
        proxy.mode.store(0, Ordering::SeqCst);
        let alt = nm
            .handle_path_failure(base, &path, ProxyPolicy::Proxy)
            .await
            .expect("应返回直连备用路径");
        assert_eq!(alt.decision.kind, "direct");
        let snap = nm.snapshot();
        assert_eq!(snap["global"]["state"], "down", "{snap}");
        let hits_after_confirm = proxy.hits.load(Ordering::SeqCst);
        assert_eq!(hits_after_confirm, 2, "确认探测应只发生一次");

        // 已确认不可用后：后续请求直接走直连，不再逐请求探测代理
        let p2 = nm.ensure_path(base, ProxyPolicy::Proxy).await.unwrap();
        assert_eq!(p2.decision.kind, "direct");
        assert_eq!(proxy.hits.load(Ordering::SeqCst), hits_after_confirm);
    }

    #[tokio::test]
    async fn proxy_state_down_direct_failure_probes_once_and_recovers() {
        use std::sync::atomic::Ordering;
        let proxy = spawn_toggle_proxy().await;
        proxy.mode.store(0, Ordering::SeqCst);
        let nm = NetworkManager::new(test_settings(proxy.url.clone()));
        let base = "http://192.0.2.10:9/v1";

        // 启动/首次探测失败 -> 全局不可用，代理策略回退直连
        let direct = nm.ensure_path(base, ProxyPolicy::Proxy).await.unwrap();
        assert_eq!(direct.decision.kind, "direct");
        let hits_after_probe = proxy.hits.load(Ordering::SeqCst);
        assert_eq!(hits_after_probe, 1);

        // 直连也失败时触发一次代理探测；代理仍不可用则返回 None（向 Agent 返回组合错误）
        let alt = nm
            .handle_path_failure(base, &direct, ProxyPolicy::Proxy)
            .await;
        assert!(alt.is_none());
        assert_eq!(
            proxy.hits.load(Ordering::SeqCst),
            hits_after_probe + 1,
            "直连失败时应做一次代理探测"
        );
        assert_eq!(nm.snapshot()["global"]["state"], "down");

        // 打开代理后再次直连失败：探测通过 -> 可改走代理重试
        proxy.mode.store(1, Ordering::SeqCst);
        let alt = nm
            .handle_path_failure(base, &direct, ProxyPolicy::Proxy)
            .await
            .expect("代理恢复后应返回代理备用路径");
        assert_eq!(alt.decision.kind, "proxy");
        assert_eq!(nm.snapshot()["global"]["state"], "up");
    }

    #[tokio::test]
    async fn failure_probe_debounce_limits_retry_storm_but_manual_probe_bypasses() {
        use std::sync::atomic::Ordering;
        let proxy = spawn_toggle_proxy().await;
        proxy.mode.store(0, Ordering::SeqCst);
        let mut st = test_settings(proxy.url.clone());
        st.failure_probe_debounce_seconds = 60;
        let nm = NetworkManager::new(st);
        let base = "http://192.0.2.10:9/v1";
        let direct = nm.ensure_path(base, ProxyPolicy::Proxy).await.unwrap();
        assert_eq!(direct.decision.kind, "direct");
        let hits = proxy.hits.load(Ordering::SeqCst);

        // 刚探测失败，处于去抖窗口内：直连失败的重复请求不会反复探测代理
        for _ in 0..5 {
            let alt = nm
                .handle_path_failure(base, &direct, ProxyPolicy::Proxy)
                .await;
            assert!(alt.is_none());
        }
        assert_eq!(proxy.hits.load(Ordering::SeqCst), hits);

        // 手动检测不受去抖限制：打开代理后手动检测立即恢复
        proxy.mode.store(1, Ordering::SeqCst);
        let snap = nm.probe_now().await;
        assert_eq!(snap["global"]["state"], "up", "{snap}");
        assert_eq!(proxy.hits.load(Ordering::SeqCst), hits + 1);
    }

    #[tokio::test]
    async fn auto_direct_failure_learns_proxy_and_success_remembers_path() {
        use std::sync::atomic::Ordering;
        let proxy = spawn_toggle_proxy().await;
        let nm = NetworkManager::new(test_settings(proxy.url.clone()));
        let base = "http://192.0.2.10:9/v1";

        // 自动模式：初始直连优先，不主动探测代理
        let direct = nm.ensure_path(base, ProxyPolicy::Auto).await.unwrap();
        assert_eq!(direct.decision.kind, "direct");
        assert_eq!(proxy.hits.load(Ordering::SeqCst), 0);

        // 直连失败 -> 探测代理通过 -> 同请求可改走代理
        let alt = nm
            .handle_path_failure(base, &direct, ProxyPolicy::Auto)
            .await
            .expect("应返回代理备用路径");
        assert_eq!(alt.decision.kind, "proxy");
        nm.note_success(base, &alt, ProxyPolicy::Auto);

        // 后续同供应商请求直接走已验证代理，不再探测
        let hits = proxy.hits.load(Ordering::SeqCst);
        for _ in 0..3 {
            let p = nm.ensure_path(base, ProxyPolicy::Auto).await.unwrap();
            assert_eq!(p.decision.kind, "proxy");
        }
        assert_eq!(proxy.hits.load(Ordering::SeqCst), hits);
    }

    #[tokio::test]
    async fn provider_specific_failure_marks_direct_without_degrading_global_proxy() {
        let proxy = spawn_toggle_proxy().await;
        let nm = NetworkManager::new(test_settings(proxy.url.clone()));
        let base_a = "http://provider-a.invalid/v1";
        let base_b = "http://provider-b.invalid/v1";
        // 代理可用
        let p_a = nm.ensure_path(base_a, ProxyPolicy::Proxy).await.unwrap();
        assert_eq!(p_a.decision.kind, "proxy");
        // 假设 A 经代理失败但全局确认代理仍正常、A 直连重试成功
        let direct_a = nm.ensure_path(base_a, ProxyPolicy::Direct).await.unwrap();
        nm.note_success(base_a, &direct_a, ProxyPolicy::Proxy);
        assert_eq!(nm.snapshot()["global"]["state"], "up");
        assert_eq!(nm.hint_path(base_a).as_deref(), Some("direct"));

        // A 后续直接走直连；B 仍独立走代理
        let p_a2 = nm.ensure_path(base_a, ProxyPolicy::Proxy).await.unwrap();
        assert_eq!(p_a2.decision.kind, "direct");
        let p_b = nm.ensure_path(base_b, ProxyPolicy::Proxy).await.unwrap();
        assert_eq!(p_b.decision.kind, "proxy");
    }

    #[tokio::test]
    async fn concurrent_requests_share_single_probe() {
        let proxy = spawn_toggle_proxy().await;
        let nm = Arc::new(NetworkManager::new(test_settings(proxy.url.clone())));
        let base = "http://192.0.2.10:9/v1";
        let (a, b, c) = tokio::join!(
            nm.ensure_path(base, ProxyPolicy::Proxy),
            nm.ensure_path(base, ProxyPolicy::Proxy),
            nm.ensure_path(base, ProxyPolicy::Proxy),
        );
        assert_eq!(a.unwrap().decision.kind, "proxy");
        assert_eq!(b.unwrap().decision.kind, "proxy");
        assert_eq!(c.unwrap().decision.kind, "proxy");
        assert_eq!(
            proxy.hits.load(Ordering::SeqCst),
            1,
            "同一时刻多个请求只触发一次探测"
        );
    }
}
