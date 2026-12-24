//! 上游套餐额度探测：OpenCode Go 官方 usage 接口 + 本地预算周期回退。
//!
//! - 只对启用中的账号展示；停用账号由上层过滤。
//! - OpenCode Go 返回 rolling（5 小时）/ weekly / monthly 三窗口百分比与重置时间；
//!   未文档化端点，按窗口防御式解析，解析不到就给明确错误并回退本地预算。
//! - 归一化统一进度只在有校准样本（k 已拟合）时输出，否则 available=false。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use serde_json::{json, Value};

use crate::config::{AccountConfig, AuthKind, Config, ProviderConfig};
use crate::network::{self, NetworkManager};
use crate::runtime::{Pool, QuotaSnapshot};
use crate::store::{now_ts, LiveQuotaSample, Store};

/// 调度侧使用的实时额度窗口（只保留调度需要的字段）。
#[derive(Debug, Clone)]
pub struct LiveWindow {
    pub label: String,
    pub percent: f64,
    pub reset_at: Option<i64>,
    pub period_seconds: i64,
    pub status: String,
    /// 上游返回的完整展示窗口 JSON（used/limit/unit/symbol 等）
    pub raw: Option<Value>,
}


fn is_opencode_go(provider: &ProviderConfig) -> bool {
    let base = provider.base_url.to_ascii_lowercase();
    base.contains("opencode.ai/zen/go") || base.contains("opencode.ai/inference/go")
}

fn is_deepseek(provider: &ProviderConfig) -> bool {
    provider
        .base_url
        .to_ascii_lowercase()
        .contains("api.deepseek.com")
}

fn usage_endpoint(provider: &ProviderConfig) -> Option<String> {
    if let Some(url) = provider
        .usage_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(url.trim_end_matches('/').to_string());
    }
    // 按量余额（OpenCode Zen）没有公开余额/用量查询接口，不自动探测套餐 usage。
    if provider.effective_billing_mode() == Some("balance") {
        return None;
    }
    if is_opencode_go(provider) || provider.effective_billing_mode() == Some("plan") {
        return Some("https://opencode.ai/zen/go/v1/usage".to_string());
    }
    if is_deepseek(provider) {
        return Some("https://api.deepseek.com/user/balance".to_string());
    }
    None
}

fn period_label(seconds: i64) -> &'static str {
    if seconds <= 0 {
        "周期"
    } else if seconds <= 6 * 3600 {
        "5 小时"
    } else if seconds <= 36 * 3600 {
        "日"
    } else if seconds <= 8 * 86_400 {
        "本周"
    } else if seconds <= 32 * 86_400 {
        "本月"
    } else {
        "周期"
    }
}

fn parse_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_i64().map(|n| n as f64))
        .or_else(|| v.as_u64().map(|n| n as f64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

fn parse_reset_ts(v: &Value) -> Option<i64> {
    if let Some(s) = v.as_str() {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
            return Some(dt.timestamp());
        }
        if let Ok(n) = s.parse::<i64>() {
            return Some(if n > 1_000_000_000_000 { n / 1000 } else { n });
        }
        return None;
    }
    let n = v.as_i64()?;
    if n <= 0 {
        return None;
    }
    Some(if n > 1_000_000_000_000 { n / 1000 } else { n })
}

/// 自然月周期秒数：由重置时间往前推一个自然月得到（12-22 09:47 → 01-22 09:47 = 31 天）；
/// 无法解析时回退固定周期。
fn calendar_month_period(reset_ts: Option<i64>, fallback: i64) -> i64 {
    let Some(reset) = reset_ts else {
        return fallback;
    };
    let Some(dt) = chrono::DateTime::from_timestamp(reset, 0) else {
        return fallback;
    };
    let Some(prev) = dt.checked_sub_months(chrono::Months::new(1)) else {
        return fallback;
    };
    let secs = dt.timestamp() - prev.timestamp();
    if secs >= 28 * 86_400 {
        secs
    } else {
        fallback
    }
}

/// 解析 OpenCode Go `/zen/go/v1/usage` 响应为窗口列表。
///
/// 上游形态（未文档化，防御解析）：
/// `{"usage":{"rolling":{"status":"ok","percent":0-100,"resetsAt":ISO},
///             "weekly":{...},"monthly":{...}}}`
/// 三个窗口口径约为 $12/5h、$30/周、$60/月；端点只回百分比，
/// 因此金额为按窗口上限折算的展示值。
pub fn parse_opencode_go_usage(body: &Value, now: i64) -> Result<Vec<Value>, String> {
    let usage = body
        .get("usage")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "用量接口返回缺少 usage".to_string())?;
    const WINDOWS: [(&str, &str, f64, i64); 3] = [
        ("rolling", "5 小时", 12.0, 5 * 3600),
        ("weekly", "本周", 30.0, 7 * 86_400),
        ("monthly", "本月", 60.0, 30 * 86_400),
    ];
    let mut out = Vec::new();
    for (key, label, cap, period) in WINDOWS {
        let Some(win) = usage.get(key) else {
            continue;
        };
        let Some(percent_raw) = win.get("percent").and_then(parse_f64) else {
            continue;
        };
        let percent = percent_raw.clamp(0.0, 100.0);
        let status = win
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("ok")
            .to_string();
        // reset_at 保留上游原始重置时间供调度计算；percent=0 时不展示倒计时（占位值）。
        let reset_ts = win.get("resetsAt").and_then(parse_reset_ts);
        // OpenCode 月窗口按自然月重置（例如 12-22 → 01-22 为 31 天），
        // 周期长度按重置日往前推一个月计算，避免固定 30 天导致已过时间/日均失真。
        let period = if key == "monthly" {
            calendar_month_period(reset_ts, period)
        } else {
            period
        };
        let reset_in_seconds = if percent > 0.0 {
            reset_ts.map(|ts| (ts - now).max(0))
        } else {
            None
        };
        let used = win
            .get("used")
            .and_then(parse_f64)
            .unwrap_or(cap * percent / 100.0);
        let limit = win.get("cap").and_then(parse_f64).unwrap_or(cap);
        let used_pct = if limit > 0.0 {
            (used / limit * 100.0).clamp(0.0, 100.0)
        } else {
            percent
        };
        out.push(json!({
            "key": key,
            "label": label,
            "percent": used_pct,
            "used": used,
            "limit": limit,
            "unit": "USD",
            "symbol": "$",
            "reset_in_seconds": reset_in_seconds,
            "reset_at": reset_ts,
            "period_seconds": period,
            "status": status,
            "source": "live",
        }));
    }
    if out.is_empty() {
        return Err("用量接口返回格式无法识别".into());
    }
    Ok(out)
}

/// 把 `/api/quota` 的窗口 JSON 转为调度缓存结构。
pub fn to_live_windows(windows: &[Value]) -> Vec<LiveWindow> {
    windows
        .iter()
        .filter_map(|w| {
            Some(LiveWindow {
                label: w.get("label").and_then(|v| v.as_str()).unwrap_or("周期").to_string(),
                percent: w.get("percent").and_then(parse_f64).unwrap_or(0.0),
                reset_at: w
                    .get("reset_at")
                    .and_then(|v| v.as_i64())
                    .or_else(|| {
                        w.get("reset_in_seconds")
                            .and_then(|v| v.as_i64())
                            .map(|s| now_ts() + s)
                    }),
                period_seconds: w.get("period_seconds").and_then(|v| v.as_i64()).unwrap_or(0),
                status: w.get("status").and_then(|v| v.as_str()).unwrap_or("ok").to_string(),
                raw: Some(w.clone()),
            })
        })
        .collect()
}

/// 该账号是否有可探测的用量端点且具备可用密钥（用于冷启动等待判断）。
pub fn account_probe_supported(cfg: &Config, name: &str) -> bool {
    let Some((provider, account)) = cfg.find_account(name) else {
        return false;
    };
    usage_endpoint(provider).is_some()
        && (account.has_key() || matches!(provider.auth, AuthKind::None))
}

fn probe_timeout(cfg: &Config) -> Duration {
    Duration::from_secs_f64(cfg.quota_live.probe_timeout_seconds.clamp(0.2, 30.0))
}

fn record_live_samples(store: &Store, account: &str, windows: &[Value], ts: i64) {
    for w in windows {
        if w.get("display").and_then(|v| v.as_str()) == Some("balance") {
            continue;
        }
        let Some(key) = w.get("key").and_then(|v| v.as_str()) else {
            continue;
        };
        let percent = w.get("percent").and_then(parse_f64).unwrap_or(0.0);
        let period = w.get("period_seconds").and_then(|v| v.as_i64()).unwrap_or(0);
        let reset_at = w.get("reset_at").and_then(|v| v.as_i64());
        store.add_live_quota_sample(account, key, percent, reset_at, period, ts);
    }
}

async fn probe_and_store(
    network: &NetworkManager,
    pool: &Pool,
    cfg: &Config,
    store: Option<&Store>,
    name: &str,
    provider: &ProviderConfig,
    account: &AccountConfig,
    url: &str,
) -> Result<(), String> {
    let res = tokio::time::timeout(
        probe_timeout(cfg),
        probe_opencode_go(network, provider, account, url),
    )
    .await;
    match res {
        Ok(Ok(ws)) => {
            let now = now_ts();
            if let Some(store) = store {
                record_live_samples(store, name, &ws, now);
            }
            let lw = to_live_windows(&ws);
            pool.set_live_quota(name, lw, now);
            Ok(())
        }
        Ok(Err(e)) => {
            pool.finish_live_probe(name);
            Err(e)
        }
        Err(_) => {
            pool.finish_live_probe(name);
            Err("用量接口超时".into())
        }
    }
}

/// 事件驱动：调度热路径不等待探测。仅对缓存过期/临近阈值/重置到点/429 强制的候选账号
/// 后台触发单飞探测；受最小间隔、失败指数退避与全局每分钟预算限制。
pub fn refresh_if_stale_bg(
    cfg: Arc<Config>,
    pool: Arc<Pool>,
    network: Arc<NetworkManager>,
    store: Option<Arc<Store>>,
    accounts: Vec<String>,
    force: bool,
) -> Option<tokio::task::JoinHandle<()>> {
    let now = now_ts();
    let probe_cfg = &cfg.quota_live;
    let mut jobs: Vec<(String, ProviderConfig, AccountConfig, String)> = Vec::new();
    for name in accounts {
        let Some((provider, account)) = cfg.find_account(&name) else {
            continue;
        };
        if !pool.account_active(&name) {
            continue;
        }
        let Some(url) = usage_endpoint(provider) else {
            continue;
        };
        if !account.has_key() && !matches!(provider.auth, AuthKind::None) {
            continue;
        }
        let stale = pool.live_is_stale(&name, now, probe_cfg);
        if !force && !stale {
            continue;
        }
        let ttl = pool.live_ttl_seconds(&name, now, probe_cfg);
        let failures = pool.live_probe_failures(&name);
        if !pool.begin_live_probe_ex(
            &name,
            now,
            ttl,
            probe_cfg.failure_backoff_seconds,
            failures,
            force,
            probe_cfg,
        ) {
            continue;
        }
        jobs.push((name, provider.clone(), account.clone(), url));
    }
    if jobs.is_empty() {
        return None;
    }
    Some(tokio::spawn(async move {
        let futs = jobs.into_iter().map(|(name, provider, account, url)| {
            let network = Arc::clone(&network);
            let pool = Arc::clone(&pool);
            let cfg = Arc::clone(&cfg);
            let store = store.clone();
            async move {
                let _ = probe_and_store(
                    &network,
                    &pool,
                    &cfg,
                    store.as_deref(),
                    &name,
                    &provider,
                    &account,
                    &url,
                )
                .await;
            }
        });
        let _ = join_all(futs).await;
    }))
}

/// 重置定时器：每 30s 检查是否到了窗口 reset_at，到点后对仍然活跃的账号触发一次后台刷新；
/// 空闲/未到点不产生任何上游请求。
pub fn spawn_reset_watcher(shared: crate::server::SharedState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tick.tick().await;
            let state = { shared.read().unwrap().clone() };
            let now = now_ts();
            let mut due: Vec<String> = Vec::new();
            for provider in state.cfg.providers.values() {
                if usage_endpoint(provider).is_none() {
                    continue;
                }
                for account in &provider.accounts {
                    let name = &account.name;
                    if !state.pool.account_active(name) {
                        continue;
                    }
                    let Some(windows) = state.pool.live_quota(name) else {
                        continue;
                    };
                    let fetched = state.pool.live_fetched_at(name).unwrap_or(0);
                    let reset_due = windows.iter().any(|w| {
                        w.reset_at
                            .map(|r| r <= now && fetched < r)
                            .unwrap_or(false)
                    });
                    if reset_due {
                        due.push(name.clone());
                    }
                }
            }
            if !due.is_empty() {
                let _ = refresh_if_stale_bg(
                    Arc::clone(&state.cfg),
                    Arc::clone(&state.pool),
                    Arc::clone(&state.network),
                    Some(Arc::clone(&state.store)),
                    due,
                    true,
                );
            }
        }
    });
}

/// 兼容旧调用：内部转为异步后台刷新，不再阻塞请求调度。
pub async fn refresh_if_stale(
    cfg: &Config,
    pool: &Pool,
    network: &NetworkManager,
    accounts: &[String],
) {
    // 无所有权无法 spawn；保留给非 Arc 调用者时退化为同步单飞批量（测试/工具用）。
    let now = now_ts();
    let probe_cfg = &cfg.quota_live;
    let mut jobs = Vec::new();
    for name in accounts {
        let Some((provider, account)) = cfg.find_account(name) else {
            continue;
        };
        if !pool.account_active(name) {
            continue;
        }
        let Some(url) = usage_endpoint(provider) else {
            continue;
        };
        if !account.has_key() && !matches!(provider.auth, AuthKind::None) {
            continue;
        }
        if !pool.live_is_stale(name, now, probe_cfg) {
            continue;
        }
        let ttl = pool.live_ttl_seconds(name, now, probe_cfg);
        let failures = pool.live_probe_failures(name);
        if !pool.begin_live_probe_ex(
            name,
            now,
            ttl,
            probe_cfg.failure_backoff_seconds,
            failures,
            false,
            probe_cfg,
        ) {
            continue;
        }
        jobs.push((name.clone(), provider.clone(), account.clone(), url));
    }
    if jobs.is_empty() {
        return;
    }
    let futs = jobs.into_iter().map(|(name, provider, account, url)| async move {
        let _ = probe_and_store(network, pool, cfg, None, &name, &provider, &account, &url).await;
    });
    let _ = join_all(futs).await;
}

/// 解析 DeepSeek 余额接口：`{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"12.34",...}]}`。
/// 余额没有周期上限，只做展示（`display: "balance"`）与“不可用→耗尽”判定，不伪造百分比进度。
pub fn parse_balance(body: &Value) -> Result<Vec<Value>, String> {
    let infos = body
        .get("balance_infos")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "余额接口返回缺少 balance_infos".to_string())?;
    let info = infos
        .first()
        .ok_or_else(|| "余额接口 balance_infos 为空".to_string())?;
    let total = info
        .get("total_balance")
        .and_then(parse_f64)
        .ok_or_else(|| "余额接口 total_balance 无法解析".to_string())?;
    let currency = info
        .get("currency")
        .and_then(|v| v.as_str())
        .unwrap_or("CNY")
        .to_string();
    let symbol = match currency.to_ascii_uppercase().as_str() {
        "USD" => "$".to_string(),
        "CNY" | "RMB" => "¥".to_string(),
        _ => currency.clone(),
    };
    let available = body
        .get("is_available")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    Ok(vec![json!({
        "key": "balance",
        "label": "账户余额",
        "display": "balance",
        "percent": 0.0,
        "used": 0.0,
        "limit": total,
        "balance": total,
        "unit": currency,
        "symbol": symbol,
        "reset_in_seconds": null,
        "reset_at": null,
        "period_seconds": 0,
        "status": if available { "ok" } else { "exhausted" },
        "source": "live",
    })])
}

async fn probe_opencode_go(
    network: &NetworkManager,
    provider: &ProviderConfig,
    account: &AccountConfig,
    url: &str,
) -> Result<Vec<Value>, String> {
    let policy = network::effective_proxy_policy(provider, account);
    let path = network
        .ensure_path(&provider.base_url, policy)
        .await
        .map_err(|e| format!("网络路径不可用: {e}"))?;
    if path.decision.kind == "unavailable" {
        return Err(format!("网络路径不可用: {}", path.decision.reason));
    }
    let request = path
        .client
        .get(url)
        .header("Authorization", format!("Bearer {}", account.resolved_key))
        .header("Accept", "application/json")
        .header("User-Agent", network::DEFAULT_UA)
        .timeout(Duration::from_secs(8));
    let resp = tokio::time::timeout(Duration::from_secs(9), request.send())
        .await
        .map_err(|_| "用量接口超时".to_string())?
        .map_err(|e| format!("用量接口连接失败: {e}"))?;
    let status = resp.status();
    let text = crate::upstream::read_limited_text(resp, 256 * 1024).await;
    if status.as_u16() == 403 {
        return Err("API Key 有效，但未订阅 OpenCode Go".into());
    }
    if status.as_u16() == 401 {
        return Err("API Key 无效或无权限".into());
    }
    if !status.is_success() {
        return Err(format!("用量接口返回 HTTP {}", status.as_u16()));
    }
    let body: Value =
        serde_json::from_str(&text).map_err(|e| format!("用量接口响应非 JSON: {e}"))?;
    if body.get("balance_infos").is_some() || body.get("is_available").is_some() {
        parse_balance(&body)
    } else {
        parse_opencode_go_usage(&body, now_ts())
    }
}

fn configured_window(cfg: &Config, qs: &QuotaSnapshot) -> Value {
    let limit = qs.limit_normalized;
    let used = qs.used_normalized;
    let percent = if limit > 0.0 {
        (used / limit * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    json!({
        "key": "budget",
        "label": period_label(qs.period_seconds),
        "percent": percent,
        "used": used,
        "limit": limit,
        "unit": cfg.pricing.unit,
        "symbol": "",
        "reset_in_seconds": qs.reset_in_seconds,
        "status": if percent >= 100.0 { "rate-limited" } else { "ok" },
        "source": "configured",
        "zone": qs.zone,
    })
}

fn normalized_account(qs: &QuotaSnapshot) -> Value {
    if !qs.calibrated || qs.samples < 1 || qs.limit_normalized <= 0.0 {
        return json!({ "available": false });
    }
    let percent = (qs.used_normalized / qs.limit_normalized * 100.0).clamp(0.0, 100.0);
    json!({
        "available": true,
        "used": qs.used_normalized,
        "limit": qs.limit_normalized,
        "percent": percent,
        "samples": qs.samples,
        "k": qs.k,
    })
}

fn live_window_json(w: &LiveWindow, now: i64) -> Value {
    let mut j = w.raw.clone().unwrap_or_else(|| {
        json!({
            "label": w.label,
            "percent": w.percent,
            "period_seconds": w.period_seconds,
            "status": w.status,
        })
    });
    if let Some(obj) = j.as_object_mut() {
        obj.insert("label".into(), json!(w.label));
        obj.insert("percent".into(), json!(w.percent));
        obj.insert("period_seconds".into(), json!(w.period_seconds));
        obj.insert("status".into(), json!(w.status));
        if let Some(reset) = w.reset_at {
            obj.insert("reset_at".into(), json!(reset));
            if w.percent > 0.0 {
                obj.insert("reset_in_seconds".into(), json!((reset - now).max(0)));
            } else {
                obj.insert("reset_in_seconds".into(), Value::Null);
            }
        }
    }
    j
}

/// 按桶计算资源池进度：实际用量（各账号当前周期已用百分比均值）除以标准用量
/// （理论日均使用量 × 当前周期已过时间占比），返回每桶最新样本汇总。
fn pool_progress_points(
    samples: &[LiveQuotaSample],
    active: &HashMap<String, String>,
    order: &[String],
    start: i64,
    last_end: i64,
    bucket_seconds: i64,
    bucket_count: usize,
) -> Vec<Value> {
    let mut latest: Vec<HashMap<String, (i64, f64, Option<i64>, i64)>> =
        vec![HashMap::new(); bucket_count];
    for sample in samples {
        if sample.ts < start || sample.ts >= last_end {
            continue;
        }
        if active.get(&sample.account).map(|s| s.as_str()) == Some("disabled") {
            continue;
        }
        let idx = ((sample.ts - start) / bucket_seconds) as usize;
        if idx >= bucket_count {
            continue;
        }
        let slot = latest[idx].entry(sample.account.clone()).or_insert((
            sample.ts,
            sample.percent,
            sample.reset_at,
            sample.period_seconds,
        ));
        if sample.ts >= slot.0 {
            *slot = (
                sample.ts,
                sample.percent,
                sample.reset_at,
                sample.period_seconds,
            );
        }
    }
    let mut out = Vec::new();
    for (idx, bucket) in latest.iter().enumerate() {
        if bucket.is_empty() {
            continue;
        }
        let mut actual_sum = 0.0f64;
        let mut standard_sum = 0.0f64;
        let mut count = 0usize;
        let mut accounts = Vec::new();
        for name in order {
            let Some((ts, percent, reset_at, period)) = bucket.get(name) else {
                continue;
            };
            let period = if *period > 0 { *period } else { 30 * 86_400 };
            let standard = match reset_at {
                Some(reset) => {
                    let remaining = (*reset - *ts).clamp(0, period);
                    (period - remaining) as f64 / period as f64 * 100.0
                }
                None => 100.0,
            };
            let actual = percent.clamp(0.0, 100.0);
            actual_sum += actual;
            standard_sum += standard;
            count += 1;
            accounts.push(json!({
                "name": name,
                "actual": actual,
                "standard": standard,
                "ts": *ts,
                "reset_at": *reset_at,
                "period_seconds": period,
            }));
        }
        if count == 0 {
            continue;
        }
        let actual = actual_sum / count as f64;
        let standard = standard_sum / count as f64;
        let progress = if standard > 0.05 {
            Some((actual / standard * 100.0).clamp(0.0, 999.0))
        } else {
            None
        };
        out.push(json!({
            "ts": start + idx as i64 * bucket_seconds,
            "actual": actual,
            "standard": standard,
            "progress": progress,
            "accounts": accounts,
        }));
    }
    out
}


/// 有效窗口周期：历史月度样本可能记录为固定 30 天，而自然月重置（12-22 → 01-22）
/// 实际为 31 天；当 reset_at 距离样本超过记录周期时按自然月修正。
fn effective_sample_period(period: i64, reset_at: Option<i64>, _ts: i64) -> i64 {
    let fallback = if period > 0 { period } else { 30 * 86_400 };
    // 历史样本把月度周期记为固定 30 天；OpenCode 月额度按自然月重置，按 reset_at 修正。
    if (period <= 0 || (28 * 86_400..=32 * 86_400).contains(&period)) && reset_at.is_some() {
        return calendar_month_period(reset_at, fallback);
    }
    fallback
}

/// 把周期重置时间滚动到 now 之后，返回距下一次重置的秒数（clamp 0..period）。
fn remaining_to_reset(reset_at: i64, period: i64, now: i64) -> i64 {
    let period = period.max(1);
    let mut next = reset_at;
    let mut guard = 0;
    // ts 恰好等于 reset_at 时视为刚结束上一周期（剩余 0），只有严格过期才滚动到下一次。
    while next < now && guard < 3650 {
        next = next.saturating_add(period);
        guard += 1;
    }
    (next - now).clamp(0, period)
}

/// 由样本序列计算近期日均消耗百分点：优先看最近 12 小时（避开历史跳变，
/// 当前未被调度的账号保持 0 速率），样本跨度不足时依次放宽到 24/72 小时；
/// 仍不足则回退周期日均。
fn recent_daily_rate(
    list: &[&LiveQuotaSample],
    now: i64,
    cycle_daily: Option<f64>,
) -> Option<f64> {
    let latest = *list.last()?;
    if latest.ts < now - 72 * 3600 {
        return cycle_daily;
    }
    let latest_period = effective_sample_period(latest.period_seconds, latest.reset_at, latest.ts);
    let mut same_cycle: Vec<&&LiveQuotaSample> = list
        .iter()
        .filter(|s| s.ts <= now)
        .filter(|s| match (s.reset_at, latest.reset_at) {
            (Some(a), Some(b)) => (a - b).abs() <= 60,
            (None, None) => true,
            _ => false,
        })
        .filter(|s| effective_sample_period(s.period_seconds, s.reset_at, s.ts) == latest_period)
        .collect();
    same_cycle.sort_by_key(|s| s.ts);
    for window_hours in [12i64, 24, 72] {
        let window_start = now - window_hours * 3600;
        let first = same_cycle
            .iter()
            .find(|s| s.ts >= window_start)
            .copied();
        if let Some(first) = first {
            let span_secs = latest.ts - first.ts;
            if span_secs >= 6 * 3600 {
                let delta = (latest.percent - first.percent).clamp(0.0, 100.0);
                let rate = delta / (span_secs as f64 / 86_400.0);
                if rate.is_finite() {
                    return Some(rate.max(0.0));
                }
            }
        }
    }
    // 同周期内只有很短的历史（如新建账号）：用整段跨度估算
    if let (Some(first), Some(last)) = (same_cycle.first(), same_cycle.last()) {
        let span_secs = last.ts - first.ts;
        if span_secs >= 3600 {
            let delta = (last.percent - first.percent).clamp(0.0, 100.0);
            let rate = delta / (span_secs as f64 / 86_400.0);
            if rate.is_finite() {
                return Some(rate.max(0.0));
            }
        }
    }
    cycle_daily
}

/// 资源池进度数据：历史进度曲线 + 近期速度预测 + 逐账号明细。
///
/// - 进度（`progress_pct`）= 池均已用% ÷ 池均时间进度%（<100% 落后于时间进度，>100% 超前消耗）。
/// - 历史（`history`）：每个采样点取各启用账号最新 percent 均值与对应时间进度，计算进度曲线。
/// - 预测（`forecast`）：从当前池均已用按近期（近 24 小时）日均总速率外推到最近一次续费，
///   同时按时间推进折算时间进度，得到预测进度；用量不封顶（池均已用最高 100%）。
/// - 账号明细（`accounts`）：已用、时间进度、超出进度、近期日均、重置时间、预计触顶日期。
/// - 耗尽日（`depletion_at`）：池总剩余百分点 ÷ 池近期日均总消耗。
fn pool_progress_chart(
    samples: &[LiveQuotaSample],
    active: &HashMap<String, String>,
    order: &[String],
    now: i64,
) -> Value {
    let mut by_account: HashMap<String, Vec<&LiveQuotaSample>> = HashMap::new();
    for s in samples {
        if active.get(&s.account).map(|v| v.as_str()) == Some("disabled") {
            continue;
        }
        by_account.entry(s.account.clone()).or_default().push(s);
    }
    for list in by_account.values_mut() {
        list.sort_by_key(|s| s.ts);
    }
    let total_accounts = order.len();
    if total_accounts == 0 || by_account.is_empty() {
        return json!({
            "generated_at": now,
            "used_pct": 0.0,
            "time_progress_pct": Value::Null,
            "progress_pct": Value::Null,
            "daily_pct": Value::Null,
            "days_left": Value::Null,
            "depletion_at": Value::Null,
            "next_renewal_at": Value::Null,
            "next_renewal_account": Value::Null,
            "projected_at_horizon_pct": Value::Null,
            "start_ts": Value::Null,
            "end_ts": Value::Null,
            "history": [],
            "forecast": [],
            "accounts": [],
        });
    }

    struct ChartAcc {
        name: String,
        used: f64,
        reset_at: Option<i64>,
        period: i64,
        time_progress_pct: Option<f64>,
        excess_pct: Option<f64>,
        elapsed_days: Option<f64>,
        remaining_days: Option<f64>,
        daily: Option<f64>,
        hit_cap_at: Option<i64>,
        projected_at_reset: Option<f64>,
    }

    let mut accs: Vec<ChartAcc> = Vec::new();
    for name in order {
        let Some(list) = by_account.get(name) else {
            accs.push(ChartAcc {
                name: name.clone(),
                used: 0.0,
                reset_at: None,
                period: 0,
                time_progress_pct: None,
                excess_pct: None,
                elapsed_days: None,
                remaining_days: None,
                daily: None,
                hit_cap_at: None,
                projected_at_reset: None,
            });
            continue;
        };
        let latest = list.last().expect("non-empty");
        let used = latest.percent.clamp(0.0, 100.0);
        let period = effective_sample_period(latest.period_seconds, latest.reset_at, latest.ts);
        // reset_at 若已过期，按周期滚动到下一次重置。
        let reset_at = latest.reset_at.map(|r| {
            let mut rr = r;
            let mut guard = 0;
            while rr <= now && guard < 3650 {
                rr = rr.saturating_add(period.max(1));
                guard += 1;
            }
            rr
        });
        let elapsed_days = reset_at.map(|r| {
            let rem = remaining_to_reset(r, period, latest.ts);
            (period - rem).max(0) as f64 / 86_400.0
        });
        let remaining_days = reset_at.map(|r| ((r - now).max(0) as f64) / 86_400.0);
        let time_progress_pct = reset_at.map(|r| {
            let rem = remaining_to_reset(r, period, now);
            (period - rem).max(0) as f64 / period.max(1) as f64 * 100.0
        });
        let excess_pct = time_progress_pct.map(|tp| used - tp);
        // 仅对日级及以上窗口做线性预测：5 小时窗口重置频繁，按日均外推噪音太大。
        let cycle_daily = match elapsed_days {
            Some(e) if period >= 86_400 && e >= 0.02 && latest.ts <= now => Some(used / e),
            _ => None,
        };
        let daily = if period >= 86_400 {
            recent_daily_rate(list, now, cycle_daily)
        } else {
            None
        };
        // 预计触顶时间与续费时预计已用（封顶 100%）；近期无消耗（日均为 0）时预计保持当前已用。
        let (hit_cap_at, projected_at_reset) = match (daily, reset_at) {
            (Some(d), Some(r)) if period >= 86_400 => {
                if d <= 1e-9 {
                    (None, Some(used))
                } else {
                    let t_hit = if used >= 100.0 {
                        latest.ts
                    } else {
                        latest.ts + ((100.0 - used).max(0.0) / d * 86_400.0).round() as i64
                    };
                    let days_to_reset = ((r - latest.ts).max(0) as f64) / 86_400.0;
                    let hit = if used >= 100.0 || t_hit < r {
                        Some(t_hit.min(r))
                    } else {
                        None
                    };
                    (hit, Some((used + d * days_to_reset).min(100.0)))
                }
            }
            _ => (None, None),
        };
        accs.push(ChartAcc {
            name: name.clone(),
            used,
            reset_at,
            period,
            time_progress_pct,
            excess_pct,
            elapsed_days,
            remaining_days,
            daily,
            hit_cap_at,
            projected_at_reset,
        });
    }

    let pool_used = accs.iter().map(|a| a.used).sum::<f64>() / total_accounts as f64;
    let time_vals: Vec<f64> = accs
        .iter()
        .filter_map(|a| a.time_progress_pct)
        .collect();
    let time_progress_avg = if time_vals.is_empty() {
        None
    } else {
        Some(time_vals.iter().sum::<f64>() / total_accounts as f64)
    };
    let progress_pct = time_progress_avg.and_then(|tp| {
        if tp > 0.5 {
            Some(pool_used / tp * 100.0)
        } else {
            None
        }
    });
    // 近 24 小时 / 周期日均（未满 24 小时或无新样本按周期折算）；5 小时窗口不参与日均。
    let daily_vals: Vec<f64> = accs
        .iter()
        .filter_map(|a| a.daily)
        .filter(|d| d.is_finite())
        .collect();
    let daily_avg = if daily_vals.is_empty() {
        None
    } else {
        Some(daily_vals.iter().sum::<f64>() / total_accounts as f64)
    };
    let mut next_renewal: Option<(i64, String)> = None;
    for a in &accs {
        if let Some(r) = a.reset_at {
            if r > now {
                let replace = match &next_renewal {
                    Some((cur, _)) => r < *cur,
                    None => true,
                };
                if replace {
                    next_renewal = Some((r, a.name.clone()));
                }
            }
        }
    }
    // 预测终点取最近一次续费（任一账号重置后池均构成会变化，线性外推在此之前有效）。
    let horizon = next_renewal
        .as_ref()
        .map(|(t, _)| *t)
        .unwrap_or(now + 30 * 86_400);

    // 历史进度曲线：每个采样点取各启用账号最新 percent 均值与对应时间进度。
    let earliest = by_account
        .values()
        .filter_map(|v| v.first().map(|s| s.ts))
        .filter(|ts| *ts <= now)
        .min()
        .unwrap_or(now);
    let span = (now - earliest).max(0);
    let hstep = if span > 10 * 86_400 {
        86_400
    } else if span / 3600 > 300 {
        2 * 3600
    } else {
        3600
    };
    let lists: Vec<Option<&Vec<&LiveQuotaSample>>> =
        order.iter().map(|n| by_account.get(n)).collect();
    let mut ptrs: Vec<usize> = vec![0; total_accounts];
    let mut cur_pct: Vec<f64> = vec![0.0; total_accounts];
    let mut cur_reset: Vec<Option<i64>> = vec![None; total_accounts];
    let mut cur_period: Vec<i64> = vec![0; total_accounts];
    let mut cur_seen: Vec<bool> = vec![false; total_accounts];
    let mut history: Vec<Value> = Vec::new();
    let mut t = earliest;
    loop {
        let tt = t.min(now);
        for (i, list) in lists.iter().enumerate() {
            if let Some(list) = list {
                while ptrs[i] < list.len() && list[ptrs[i]].ts <= tt {
                    let s = list[ptrs[i]];
                    cur_pct[i] = s.percent.clamp(0.0, 100.0);
                    cur_reset[i] = s.reset_at;
                    cur_period[i] = effective_sample_period(s.period_seconds, s.reset_at, s.ts);
                    cur_seen[i] = true;
                    ptrs[i] += 1;
                }
            }
        }
        let used = cur_pct.iter().sum::<f64>() / total_accounts as f64;
        let mut std_sum = 0.0f64;
        for i in 0..total_accounts {
            if !cur_seen[i] {
                continue;
            }
            if let Some(r) = cur_reset[i] {
                let period = cur_period[i].max(1);
                let rem = remaining_to_reset(r, period, tt);
                std_sum += (period - rem).max(0) as f64 / period as f64 * 100.0;
            }
        }
        let standard = std_sum / total_accounts as f64;
        let progress = if standard > 0.5 {
            Some(used / standard * 100.0)
        } else {
            None
        };
        history.push(json!({
            "ts": tt,
            "used_pct": used,
            "standard_pct": standard,
            "progress_pct": progress,
        }));
        if tt >= now {
            break;
        }
        t += hstep;
        if t > now {
            t = now;
        }
    }

    // 预测：逐账号按各自近 24 小时日均外推（单账号封顶 100%），同时按时间推进折算池均时间进度。
    let fspan = (horizon - now).max(0);
    let fstep = (((fspan as f64 / 240.0) / 3600.0).ceil() as i64).max(1) * 3600;
    let std_at = |ts: i64| -> f64 {
        let mut sum = 0.0f64;
        for a in &accs {
            if let Some(r) = a.reset_at {
                let period = a.period.max(1);
                let rem = remaining_to_reset(r, period, ts);
                sum += (period - rem).max(0) as f64 / period as f64 * 100.0;
            }
        }
        sum / total_accounts as f64
    };
    let used_at = |ts: i64| -> f64 {
        let dt_days = ((ts - now).max(0) as f64) / 86_400.0;
        let mut sum = 0.0f64;
        for a in &accs {
            let rate = a.daily.unwrap_or(0.0);
            sum += (a.used + rate * dt_days).clamp(0.0, 100.0);
        }
        sum / total_accounts as f64
    };
    let mut forecast: Vec<Value> = Vec::new();
    let mut ft = now;
    let mut depletion_at: Option<i64> = None;
    loop {
        let used = used_at(ft);
        let standard = std_at(ft);
        let progress = if standard > 0.5 {
            Some(used / standard * 100.0)
        } else {
            None
        };
        if depletion_at.is_none() && used >= 99.999 {
            depletion_at = Some(ft);
        }
        forecast.push(json!({
            "ts": ft,
            "used_pct": used,
            "standard_pct": standard,
            "progress_pct": progress,
        }));
        if ft >= horizon {
            break;
        }
        ft += fstep;
        if ft > horizon {
            ft = horizon;
        }
    }
    let days_left = depletion_at.map(|ts| ((ts - now).max(0) as f64) / 86_400.0);
    let projected_at_horizon = Some(used_at(horizon));
    let accounts_json: Vec<Value> = accs
        .iter()
        .map(|a| {
            json!({
                "name": a.name,
                "used_pct": a.used,
                "reset_at": a.reset_at,
                "reset_in_seconds": a.reset_at.map(|r| (r - now).max(0)),
                "period_seconds": a.period,
                "elapsed_days": a.elapsed_days,
                "remaining_days": a.remaining_days,
                "time_progress_pct": a.time_progress_pct,
                "excess_pct": a.excess_pct,
                "daily_pct": a.daily,
                "hit_cap_at": a.hit_cap_at,
                "projected_at_reset_pct": a.projected_at_reset,
            })
        })
        .collect();
    json!({
        "generated_at": now,
        "used_pct": pool_used,
        "time_progress_pct": time_progress_avg,
        "progress_pct": progress_pct,
        "daily_pct": daily_avg,
        "days_left": days_left,
        "depletion_at": depletion_at,
        "next_renewal_at": next_renewal.as_ref().map(|(t, _)| *t),
        "next_renewal_account": next_renewal.as_ref().map(|(_, n)| n.clone()),
        "projected_at_horizon_pct": projected_at_horizon,
        "start_ts": earliest,
        "end_ts": horizon,
        "history": history,
        "forecast": forecast,
        "accounts": accounts_json,
    })
}

/// 由最新一个进度桶估算资源池耗尽日期与最早重置日期。
///
/// 平均每日使用量按每个账号当前周期已过时间折算：actual ÷ 已过天数；
/// 资源池剩余量按各账号实际已用百分比均值计算，因此耗时 = 剩余百分比 ÷ 平均每日使用量。
/// 最早重置日期取最新样本中各账号当前周期的最近一次 `reset_at`（已过期的按周期向后滚动）。
fn pool_progress_forecast(progress: &[Value], now: i64) -> Value {
    if progress.is_empty() {
        return json!({
            "avg_daily_usage": null,
            "days_left": null,
            "depletion_at": null,
            "earliest_reset_at": null,
        });
    }
    // 每个账号取所有进度桶中最新的样本，避免最后一个桶缺少个别账号样本。
    let mut latest_by_account: HashMap<String, (i64, f64, f64, Option<i64>, i64)> = HashMap::new();
    for point in progress {
        let point_ts = point.get("ts").and_then(Value::as_i64).unwrap_or(now);
        let Some(accounts) = point.get("accounts").and_then(Value::as_array) else {
            continue;
        };
        for acc in accounts {
            let Some(name) = acc.get("name").and_then(Value::as_str) else {
                continue;
            };
            let ts = acc.get("ts").and_then(Value::as_i64).unwrap_or(point_ts);
            let actual = acc
                .get("actual")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .clamp(0.0, 100.0);
            let standard = acc.get("standard").and_then(Value::as_f64).unwrap_or(0.0);
            let reset_at = acc.get("reset_at").and_then(Value::as_i64);
            let period = acc
                .get("period_seconds")
                .and_then(Value::as_i64)
                .filter(|p| *p > 0)
                .unwrap_or(30 * 86_400);
            let replace = latest_by_account
                .get(name)
                .map(|cur| ts >= cur.0)
                .unwrap_or(true);
            if replace {
                latest_by_account.insert(name.to_string(), (ts, actual, standard, reset_at, period));
            }
        }
    }
    let mut actual_sum = 0.0f64;
    let mut count = 0usize;
    let mut daily_sum = 0.0f64;
    let mut daily_count = 0usize;
    let mut earliest_reset: Option<i64> = None;
    for (_, (sample_ts, actual, standard, reset_at, period)) in &latest_by_account {
        actual_sum += *actual;
        count += 1;
        let elapsed_secs = match reset_at {
            Some(reset) => (*period - (*reset - *sample_ts).clamp(0, *period)).max(0),
            None => ((*standard / 100.0) * *period as f64).round() as i64,
        };
        if elapsed_secs > 0 {
            let elapsed_days = elapsed_secs as f64 / 86_400.0;
            if elapsed_days > 0.0 {
                daily_sum += *actual / elapsed_days;
                daily_count += 1;
            }
        }
        if let Some(reset) = reset_at {
            let mut next = *reset;
            if next <= now && *period > 0 {
                let diff = now.saturating_sub(next);
                next += (diff / *period + 1) * *period;
            }
            earliest_reset = Some(earliest_reset.map_or(next, |cur| cur.min(next)));
        }
    }
    let actual_avg = if count > 0 {
        actual_sum / count as f64
    } else {
        0.0
    };
    let avg_daily_usage = if daily_count > 0 {
        Some(daily_sum / daily_count as f64)
    } else {
        None
    };
    let remaining = (100.0 - actual_avg).max(0.0);
    let days_left = avg_daily_usage.and_then(|daily| {
        if daily > 1e-6 {
            Some((remaining / daily).max(0.0))
        } else {
            None
        }
    });
    let depletion_at = days_left.map(|days| now + (days * 86_400.0).round() as i64);
    json!({
        "avg_daily_usage": avg_daily_usage,
        "days_left": days_left,
        "depletion_at": depletion_at,
        "earliest_reset_at": earliest_reset,
    })
}

/// 资源池额度历史：按所选额度窗口与时间轴（5小时/天/周/月）聚合每个时间桶内各账号的
/// 实际消耗百分比（采样差值，自动识别重置），柱总高为各 API 消耗百分比之和，供堆叠着色。
/// 时间轴按最早样本桶靠左对齐（保持标准槽位数，最早数据不再挤在最右端），并返回按桶的
/// 资源池进度（实际用量 / 标准用量）。
pub fn quota_history(
    cfg: &Config,
    pool: &Pool,
    store: &Store,
    window: &str,
    axis: &str,
    now: i64,
) -> Value {
    let (norm_window, sample_keys, baseline_per_hour) = match window {
        "monthly" | "month" => ("monthly", vec!["monthly"], 100.0 / (30.0 * 24.0)),
        "weekly" | "week" => ("weekly", vec!["weekly"], 100.0 / (7.0 * 24.0)),
        "5h" | "rolling" => ("5h", vec!["rolling", "5h"], 100.0 / 5.0),
        _ => return json!({"error": "invalid window"}),
    };
    // 时间轴的桶粒度：5h→每小时、天→每小时、周→每天、月→每天。
    let (range_seconds, bucket_seconds) = match axis {
        "5h" => (5 * 3600i64, 3600i64),
        "day" => (24 * 3600, 3600),
        "week" => (7 * 86_400, 86_400),
        "month" => (30 * 86_400, 86_400),
        _ => return json!({"error": "invalid axis"}),
    };
    let active: HashMap<String, String> = pool
        .snapshot()
        .into_iter()
        .filter_map(|v| {
            let name = v.get("name")?.as_str()?.to_string();
            let state = v.get("state").and_then(|s| s.as_str()).unwrap_or("idle").to_string();
            Some((name, state))
        })
        .collect();
    // 按供应商配置顺序输出贡献账号，停用账号不参与。
    let mut order: Vec<String> = Vec::new();
    for provider in cfg.providers.values() {
        for account in &provider.accounts {
            if active.get(&account.name).map(|s| s.as_str()) != Some("disabled") {
                order.push(account.name.clone());
            }
        }
    }
    let last_end = ((now / bucket_seconds) + 1) * bucket_seconds;
    let standard_start = last_end - range_seconds;
    // 多取 7 天样本作为前一状态，才能计算首个桶的消耗差值。
    let samples: Vec<LiveQuotaSample> =
        store.live_quota_samples(&sample_keys, standard_start - 7 * 86_400);
    // 时间轴按最早样本桶靠左对齐，标准槽位数不变；无样本时保留完整窗口。
    let earliest_ts = samples
        .iter()
        .filter(|s| {
            s.ts >= standard_start
                && s.ts < last_end
                && active.get(&s.account).map(|v| v.as_str()) != Some("disabled")
        })
        .map(|s| s.ts)
        .min();
    let start = earliest_ts
        .map(|ts| (ts / bucket_seconds) * bucket_seconds)
        .unwrap_or(standard_start)
        .max(standard_start);
    let bucket_count = (((last_end - start) / bucket_seconds).max(1)) as usize;
    let mut by_bucket: Vec<HashMap<String, f64>> = vec![HashMap::new(); bucket_count];
    let mut prev: HashMap<String, (f64, Option<i64>)> = HashMap::new();
    for sample in &samples {
        if active.get(&sample.account).map(|s| s.as_str()) == Some("disabled") {
            prev.insert(sample.account.clone(), (sample.percent, sample.reset_at));
            continue;
        }
        let delta = match prev.get(&sample.account) {
            Some((prev_pct, prev_reset_at)) => {
                let reset_shift = match (prev_reset_at, sample.reset_at) {
                    (Some(a), Some(b)) => (a - b).abs() > 60,
                    _ => false,
                };
                let reset = sample.percent + 0.001 < *prev_pct
                    || (reset_shift && sample.percent <= *prev_pct + 0.001);
                if reset {
                    sample.percent.clamp(0.0, 100.0)
                } else {
                    (sample.percent - *prev_pct).max(0.0).min(100.0)
                }
            }
            // 首个样本没有可比差值，等待下一次探测。
            None => 0.0,
        };
        prev.insert(sample.account.clone(), (sample.percent, sample.reset_at));
        let _ = sample.period_seconds;
        if sample.ts < start || sample.ts >= last_end {
            continue;
        }
        let idx = ((sample.ts - start) / bucket_seconds) as usize;
        if idx < bucket_count && delta > 0.0001 {
            *by_bucket[idx].entry(sample.account.clone()).or_insert(0.0) += delta;
        }
    }
    let mut points = Vec::with_capacity(bucket_count);
    for (i, bucket) in by_bucket.iter().enumerate() {
        let ts = start + i as i64 * bucket_seconds;
        let mut accounts = Vec::new();
        let mut total = 0.0f64;
        for name in &order {
            if let Some(consumed) = bucket.get(name) {
                if *consumed > 0.0001 {
                    total += *consumed;
                    accounts.push(json!({"name": name, "consumed": consumed}));
                }
            }
        }
        points.push(json!({"ts": ts, "total": total, "accounts": accounts}));
    }
    let progress = pool_progress_points(
        &samples,
        &active,
        &order,
        start,
        last_end,
        bucket_seconds,
        bucket_count,
    );
    let forecast = pool_progress_forecast(&progress, now);
    let progress_chart = pool_progress_chart(&samples, &active, &order, now);
    json!({
        "window": norm_window,
        "axis": axis,
        "generated_at": now,
        "range_seconds": range_seconds,
        "bucket_seconds": bucket_seconds,
        "start_ts": start,
        "end_ts": last_end,
        "baseline_per_hour": baseline_per_hour,
        "points": points,
        "progress": progress,
        "forecast": forecast,
        "progress_chart": progress_chart,
    })
}

pub async fn quota_payload(
    cfg: &Config,
    pool: &Pool,
    network: &NetworkManager,
    store: &Store,
    force: bool,
) -> Value {
    let now = now_ts();
    let snap_shadow: HashMap<String, Value> = pool
        .snapshot()
        .into_iter()
        .filter_map(|v| {
            let name = v.get("name").and_then(|n| n.as_str())?.to_string();
            Some((name, v))
        })
        .collect();
    let quotas = pool.quota_snapshots();

    // 只处理启用中的账号；停用的 API 不展示。
    let mut active: Vec<(&ProviderConfig, &AccountConfig, &Value)> = Vec::new();
    for provider in cfg.providers.values() {
        for account in &provider.accounts {
            let Some(snap) = snap_shadow.get(&account.name) else {
                continue;
            };
            if snap.get("state").and_then(|s| s.as_str()) == Some("disabled") {
                continue;
            }
            active.push((provider, account, snap));
        }
    }

    // 触发探测：仅过期/强制账号，且经过单飞、最小间隔、失败退避和全局预算。
    let probe_cfg = &cfg.quota_live;
    let mut jobs: Vec<(String, ProviderConfig, AccountConfig, String)> = Vec::new();
    for (provider, account, _) in &active {
        let Some(url) = usage_endpoint(provider) else {
            continue;
        };
        if !account.has_key() && !matches!(provider.auth, AuthKind::None) {
            continue;
        }
        let stale = pool.live_is_stale(&account.name, now, probe_cfg);
        if !force && !stale {
            continue;
        }
        let ttl = pool.live_ttl_seconds(&account.name, now, probe_cfg);
        let failures = pool.live_probe_failures(&account.name);
        if pool.begin_live_probe_ex(
            &account.name,
            now,
            ttl,
            probe_cfg.failure_backoff_seconds,
            failures,
            force,
            probe_cfg,
        ) {
            jobs.push((account.name.clone(), (*provider).clone(), (*account).clone(), url));
        }
    }
    let mut probe_errors: HashMap<String, String> = HashMap::new();
    if !jobs.is_empty() {
        let futs = jobs.into_iter().map(|(name, provider, account, url)| async move {
            let res = probe_and_store(network, pool, cfg, Some(store), &name, &provider, &account, &url).await;
            (name, res)
        });
        for (name, res) in join_all(futs).await {
            if let Err(e) = res {
                probe_errors.insert(name, e);
            }
        }
    }

    let mut accounts_out: Vec<Value> = Vec::new();
    let mut norm_used = 0.0f64;
    let mut norm_limit = 0.0f64;
    let mut norm_accounts: Vec<Value> = Vec::new();

    for (provider, account, snap) in active.into_iter() {
        let qs = quotas.get(&account.name);
        let has_url = usage_endpoint(provider).is_some();
        let key_missing = !account.has_key() && !matches!(provider.auth, AuthKind::None);
        let cached = pool.live_quota(&account.name);
        let mut error: Option<String> = None;
        let (source, windows) = if let Some(lw) = cached {
            if key_missing {
                error = Some("账号未配置 API Key".to_string());
            }
            if let Some(e) = probe_errors.get(&account.name) {
                error = Some(e.clone());
            }
            let ws: Vec<Value> = lw.iter().map(|w| live_window_json(w, now)).collect();
            ("live", ws)
        } else if key_missing {
            error = Some("账号未配置 API Key".to_string());
            match qs {
                Some(q) => ("configured", vec![configured_window(cfg, q)]),
                None => ("error", Vec::new()),
            }
        } else if let Some(e) = probe_errors.get(&account.name) {
            error = Some(e.clone());
            match qs {
                Some(q) => ("configured", vec![configured_window(cfg, q)]),
                None => ("error", Vec::new()),
            }
        } else if has_url {
            // 有探测端点但没有缓存，且本轮因预算/退避/单飞未刷新：回退配置额度或标错误
            error = Some("等待下一次额度探测".to_string());
            match qs {
                Some(q) => ("configured", vec![configured_window(cfg, q)]),
                None => ("error", Vec::new()),
            }
        } else if provider.effective_billing_mode() == Some("balance") {
            // 按量余额（如 OpenCode Zen）：无公开余额接口，按量统计本地请求。
            match qs {
                Some(q) => ("configured", vec![configured_window(cfg, q)]),
                None => ("free", Vec::new()),
            }
        } else {
            match qs {
                Some(q) => ("configured", vec![configured_window(cfg, q)]),
                None => ("free", Vec::new()),
            }
        };

        let normalized = qs.map(normalized_account).unwrap_or_else(|| json!({"available": false}));
        if normalized.get("available").and_then(|v| v.as_bool()) == Some(true) {
            let u = normalized.get("used").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let l = normalized.get("limit").and_then(|v| v.as_f64()).unwrap_or(0.0);
            norm_used += u;
            norm_limit += l;
            norm_accounts.push(json!({
                "name": account.name,
                "used": u,
                "limit": l,
                "percent": normalized.get("percent").and_then(|v| v.as_f64()).unwrap_or(0.0),
            }));
        }
        accounts_out.push(json!({
            "name": account.name,
            "provider": provider.name,
            "billing_mode": provider.effective_billing_mode(),
            "state": snap.get("state").cloned().unwrap_or(json!("idle")),
            "active": snap.get("active").cloned().unwrap_or(json!(0)),
            "max_concurrency": snap.get("max_concurrency").cloned().unwrap_or(json!(3)),
            "source": source,
            "error": error,
            "updated_at": pool.live_fetched_at(&account.name),
            "windows": windows,
            "normalized": normalized,
        }));
    }

    let normalized_summary = if norm_accounts.is_empty() {
        json!({ "available": false, "accounts": [] })
    } else {
        let percent = if norm_limit > 0.0 {
            (norm_used / norm_limit * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        json!({
            "available": true,
            "used": norm_used,
            "limit": norm_limit,
            "percent": percent,
            "unit": cfg.pricing.unit,
            "accounts": norm_accounts,
        })
    };

    json!({
        "generated_at": now,
        "pricing_unit": cfg.pricing.unit,
        "currency": cfg.pricing.currency,
        "currency_symbol": cfg.pricing.currency_symbol,
        "accounts": accounts_out,
        "normalized": normalized_summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_opencode_go_windows_defensively() {
        let body = json!({
            "usage": {
                "rolling": {"status": "ok", "percent": 25, "resetsAt": "2026-12-16T20:00:00Z"},
                "weekly": {"status": "ok", "percent": "40.5"},
                "monthly": {"status": "rate-limited", "percent": 100, "resetsAt": 1798761600}
            }
        });
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-16T18:00:00Z")
            .unwrap()
            .timestamp();
        let ws = parse_opencode_go_usage(&body, now).unwrap();
        assert_eq!(ws.len(), 3);
        assert_eq!(ws[0]["key"], "rolling");
        assert_eq!(ws[0]["label"], "5 小时");
        assert!((ws[0]["limit"].as_f64().unwrap() - 12.0).abs() < 1e-9);
        assert!((ws[0]["used"].as_f64().unwrap() - 3.0).abs() < 1e-9);
        assert_eq!(ws[0]["reset_in_seconds"], 7200);
        assert_eq!(ws[1]["key"], "weekly");
        assert!((ws[1]["percent"].as_f64().unwrap() - 40.5).abs() < 1e-9);
        assert_eq!(ws[2]["status"], "rate-limited");
        assert_eq!(ws[2]["label"], "本月");
    }

    #[test]
    fn zero_percent_drops_placeholder_reset() {
        let body = json!({
            "usage": {
                "rolling": {"status": "ok", "percent": 0, "resetsAt": "2026-12-16T23:00:00Z"},
                "weekly": {"status": "ok", "percent": 0, "resetsAt": "2026-12-20T00:00:00Z"}
            }
        });
        let ws = parse_opencode_go_usage(&body, 1_700_000_000).unwrap();
        assert_eq!(ws.len(), 2);
        assert!(ws[0]["reset_in_seconds"].is_null());
        assert!(ws[1]["reset_in_seconds"].is_null());
    }

    #[test]
    fn rejects_unknown_shape() {
        assert!(parse_opencode_go_usage(&json!({"ok": true}), 0).is_err());
        assert!(parse_opencode_go_usage(&json!({"usage": {}}), 0).is_err());
    }

    #[test]
        fn progress_chart_builds_pool_history_linear_forecast_and_per_account_rows() {
        let now = 1_800_000_000_i64;
        let period = 30 * 86_400_i64;
        // 两个账号都在 now-10 天周期开始（已过 10 天，还剩 20 天）
        let reset = now + 20 * 86_400;
        let active: HashMap<String, String> = [("A", "idle"), ("B", "idle")]
            .into_iter()
            .map(|(n, s)| (n.to_string(), s.to_string()))
            .collect();
        let order = vec!["A".to_string(), "B".to_string()];
        let samples = vec![
            LiveQuotaSample { ts: now - 10 * 86_400, account: "A".into(), percent: 10.0, reset_at: Some(reset), period_seconds: period },
            LiveQuotaSample { ts: now - 10 * 86_400, account: "B".into(), percent: 30.0, reset_at: Some(reset), period_seconds: period },
            LiveQuotaSample { ts: now - 86_400, account: "A".into(), percent: 20.0, reset_at: Some(reset), period_seconds: period },
            LiveQuotaSample { ts: now - 86_400, account: "B".into(), percent: 40.0, reset_at: Some(reset), period_seconds: period },
            LiveQuotaSample { ts: now, account: "A".into(), percent: 50.0, reset_at: Some(reset), period_seconds: period },
            LiveQuotaSample { ts: now, account: "B".into(), percent: 50.0, reset_at: Some(reset), period_seconds: period },
        ];
        let pc = pool_progress_chart(&samples, &active, &order, now);
        // reset=now+20d 是自然月 31 天周期（12-32d 区间按 reset_at 自然月修正）：已过 11/31 天
        let expected_tp = 11.0 / 31.0 * 100.0;
        assert!((pc["used_pct"].as_f64().unwrap() - 50.0).abs() < 1e-6, "{pc}");
        assert!((pc["time_progress_pct"].as_f64().unwrap() - expected_tp).abs() < 1e-6, "{pc}");
        assert!((pc["progress_pct"].as_f64().unwrap() - 50.0 / expected_tp * 100.0).abs() < 1e-6, "{pc}");
        // 近 24 小时：A 20→50 (+30%/天)，B 40→50 (+10%/天)；池均日均 = (30+10)/2 = 20%/天
        assert!((pc["daily_pct"].as_f64().unwrap() - 20.0).abs() < 1e-6, "{pc}");
        // A 1.67 天封顶 100%，B 5 天到 100% → 池均用时 5 天达到 100%
        assert!((pc["days_left"].as_f64().unwrap() - 5.0).abs() < 0.05, "{pc}");
        let dep = pc["depletion_at"].as_i64().unwrap();
        assert_eq!(dep, now + 5 * 86_400, "{pc}");
        assert_eq!(pc["next_renewal_at"].as_i64().unwrap(), reset);
        // 预测按逐账号封顶 100% 外推：到续费日池均已用 = 100%
        let fcst = pc["forecast"].as_array().unwrap();
        let last = fcst.last().unwrap();
        assert_eq!(last["ts"].as_i64().unwrap(), reset);
        assert!((last["used_pct"].as_f64().unwrap() - 100.0).abs() < 1e-6, "{last}");
        assert!((pc["projected_at_horizon_pct"].as_f64().unwrap() - 100.0).abs() < 1e-6, "{pc}");
        // 历史：起点是最早样本；首点池均已用 = (10 + 30) / 2 = 20%，末点 = 50%
        let hist = pc["history"].as_array().unwrap();
        assert_eq!(hist.first().unwrap()["ts"].as_i64().unwrap(), now - 10 * 86_400);
        assert_eq!(hist.last().unwrap()["ts"].as_i64().unwrap(), now);
        assert!((hist.first().unwrap()["used_pct"].as_f64().unwrap() - 20.0).abs() < 1e-6);
        assert!((hist.last().unwrap()["used_pct"].as_f64().unwrap() - 50.0).abs() < 1e-6);
        assert!(hist.last().unwrap()["progress_pct"].as_f64().unwrap() > 140.0);
        // 账号明细：近期日均与预计触顶
        let accs = pc["accounts"].as_array().unwrap();
        assert_eq!(accs.len(), 2);
        let a = accs.iter().find(|x| x["name"] == "A").unwrap();
        let b = accs.iter().find(|x| x["name"] == "B").unwrap();
        assert!((a["used_pct"].as_f64().unwrap() - 50.0).abs() < 1e-6);
        assert!((a["daily_pct"].as_f64().unwrap() - 30.0).abs() < 1e-6, "{a}");
        assert!((b["daily_pct"].as_f64().unwrap() - 10.0).abs() < 1e-6, "{b}");
        assert!((a["time_progress_pct"].as_f64().unwrap() - expected_tp).abs() < 1e-6, "{a}");
        assert!((a["excess_pct"].as_f64().unwrap() - (50.0 - expected_tp)).abs() < 1e-6, "{a}");
        assert!(a["hit_cap_at"].as_i64().unwrap() > now);
        assert!(b["hit_cap_at"].as_i64().unwrap() > a["hit_cap_at"].as_i64().unwrap());
        assert!((a["projected_at_reset_pct"].as_f64().unwrap() - 100.0).abs() < 1e-6, "{a}");
    }

    #[test]
    fn progress_chart_marks_new_account_without_samples_and_handles_missing() {
        let now = 1_800_000_000_i64;
        let active: HashMap<String, String> = [("A", "idle"), ("New", "idle")]
            .into_iter()
            .map(|(n, s)| (n.to_string(), s.to_string()))
            .collect();
        let order = vec!["A".to_string(), "New".to_string()];
        let reset = now + 29 * 86_400;
        let samples = vec![
            LiveQuotaSample { ts: now - 86_400, account: "A".into(), percent: 10.0, reset_at: Some(reset), period_seconds: 30 * 86_400 },
            LiveQuotaSample { ts: now, account: "A".into(), percent: 20.0, reset_at: Some(reset), period_seconds: 30 * 86_400 },
        ];
        let pc = pool_progress_chart(&samples, &active, &order, now);
        // 新账号无样本按 0 计：池均已用 = (20 + 0) / 2 = 10%
        assert!((pc["used_pct"].as_f64().unwrap() - 10.0).abs() < 1e-6, "{pc}");
        let accs = pc["accounts"].as_array().unwrap();
        assert_eq!(accs.len(), 2);
        assert!(accs.iter().any(|a| a["name"] == "New" && a["used_pct"] == 0.0));
        // 空样本时返回空结构而不是报错
        let _empty: HashMap<String, String> = HashMap::new();
        let none = pool_progress_chart(&[], &active, &order, now);
        assert_eq!(none["history"].as_array().unwrap().len(), 0);
        assert!(none["daily_pct"].is_null());
    }

    #[test]
    fn progress_forecast_computes_avg_daily_depletion_and_earliest_reset() {
        let now = 1_800_000_000_i64;
        let period = 30 * 86_400_i64;
        let reset = now + 20 * 86_400;
        // 已过 10 天，实际 25% → 平均每日 2.5%；剩余 75% → 30 天后耗尽。
        let progress = vec![json!({
            "ts": now - 86_400,
            "actual": 25.0,
            "standard": 33.3333,
            "accounts": [{
                "name": "A",
                "actual": 25.0,
                "standard": 33.3333,
                "ts": now,
                "reset_at": reset,
                "period_seconds": period
            }]
        })];
        let fc = pool_progress_forecast(&progress, now);
        assert!((fc["avg_daily_usage"].as_f64().unwrap() - 2.5).abs() < 1e-6, "{fc}");
        assert!((fc["days_left"].as_f64().unwrap() - 30.0).abs() < 1e-6, "{fc}");
        assert_eq!(fc["depletion_at"].as_i64().unwrap(), now + 30 * 86_400);
        assert_eq!(fc["earliest_reset_at"].as_i64().unwrap(), reset);
    }

    #[test]
    fn progress_forecast_rolls_past_reset_and_picks_earliest() {
        let now = 1_800_000_000_i64;
        let period = 7 * 86_400_i64;
        let past = now - 2 * 86_400;
        let future = now + 4 * 86_400;
        let progress = vec![json!({
            "ts": now,
            "actual": 50.0,
            "standard": 50.0,
            "accounts": [
                {"name": "A", "actual": 50.0, "standard": 50.0, "ts": now, "reset_at": past, "period_seconds": period},
                {"name": "B", "actual": 50.0, "standard": 50.0, "ts": now, "reset_at": future, "period_seconds": period}
            ]
        })];
        let fc = pool_progress_forecast(&progress, now);
        // A 的 reset_at 已过：按周期向后滚动到 now + 5 天；B 为 now + 4 天，取更早的 B。
        assert_eq!(fc["earliest_reset_at"].as_i64().unwrap(), future);
        // A 已过 7 天：50/7；B 已过 3 天：50/3；平均每日 = (50/7 + 50/3) / 2。
        let expected = (50.0 / 7.0 + 50.0 / 3.0) / 2.0;
        assert!((fc["avg_daily_usage"].as_f64().unwrap() - expected).abs() < 1e-6, "{fc}");
    }

    #[test]
    fn calendar_month_period_uses_natural_month_length() {
        // 2027-01-22 09:47:15 重置，往前推到 2026-12-22 09:47:15 = 31 天
        let reset = chrono::DateTime::parse_from_rfc3339("2027-01-22T09:47:15+08:00")
            .unwrap()
            .timestamp();
        assert_eq!(calendar_month_period(Some(reset), 30 * 86_400), 31 * 86_400);
        // 2027-02-12 16:51:38 → 2027-01-12 16:51:38 = 31 天
        let jan = chrono::DateTime::parse_from_rfc3339("2027-02-12T16:51:38+08:00")
            .unwrap()
            .timestamp();
        assert_eq!(calendar_month_period(Some(jan), 30 * 86_400), 31 * 86_400);
        // 3 月 15 日 → 2 月 15 日 = 28 天（2027 非闰年）
        let mar = chrono::DateTime::parse_from_rfc3339("2027-03-15T08:00:00+08:00")
            .unwrap()
            .timestamp();
        assert_eq!(calendar_month_period(Some(mar), 30 * 86_400), 28 * 86_400);
        // 无法解析时回退
        assert_eq!(calendar_month_period(None, 30 * 86_400), 30 * 86_400);
    }

    #[test]
    fn period_labels() {
        assert_eq!(period_label(18_000), "5 小时");
        assert_eq!(period_label(604_800), "本周");
        assert_eq!(period_label(2_592_000), "本月");
    }

    #[test]
    fn parses_deepseek_balance() {
        let body = json!({
            "is_available": true,
            "balance_infos": [{"currency": "CNY", "total_balance": "12.34", "granted_balance": "0.00", "topped_up_balance": "12.34"}]
        });
        let ws = parse_balance(&body).unwrap();
        assert_eq!(ws.len(), 1);
        assert_eq!(ws[0]["display"], "balance");
        assert_eq!(ws[0]["label"], "账户余额");
        assert_eq!(ws[0]["symbol"], "¥");
        assert_eq!(ws[0]["status"], "ok");
        assert!((ws[0]["balance"].as_f64().unwrap() - 12.34).abs() < 1e-9);
        assert_eq!(ws[0]["period_seconds"], 0);

        let off = parse_balance(&json!({"is_available": false, "balance_infos": [{"currency": "USD", "total_balance": "0"}]})).unwrap();
        assert_eq!(off[0]["status"], "exhausted");
        assert_eq!(off[0]["symbol"], "$");
        assert!(parse_balance(&json!({"is_available": true})).is_err());
    }
}
