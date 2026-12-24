//! 官方订阅套餐额度（ChatGPT / Codex 与 Claude Code）查询与用量对比。
//!
//! 只读取本机客户端已经登录的 OAuth 凭据并查询官方用量端点，不修改客户端配置、
//! 不输出或记录任何 token/凭据内容；查询失败只返回脱敏错误信息。
//! 解析口径与 CC Switch `services/subscription.rs` 对齐（Claude 兼容顶层与 `limits[]`
//! 模型专属周限额 / `extra_usage`；Codex 兼容 5h / 7d / 30d 窗口、套餐名、Credits 与
//! 重置次数），后续新增官方套餐只需扩展凭证读取与解析。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use crate::agents::AgentRuntime;
use crate::config::ProxyPolicy;
use crate::network::NetworkManager;
use crate::store::{now_ts, Store};

pub const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
pub const CODEX_RESET_CREDITS_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";

const CLAUDE_KNOWN_TIERS: &[&str] = &[
    "five_hour",
    "seven_day",
    "seven_day_fable",
    "seven_day_opus",
    "seven_day_sonnet",
];

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OfficialTier {
    pub name: String,
    pub utilization: f64,
    pub resets_at: Option<String>,
    pub period_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct ExtraUsage {
    pub is_enabled: bool,
    pub monthly_limit: Option<f64>,
    pub used_credits: Option<f64>,
    pub utilization: Option<f64>,
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ResetCredits {
    pub expires_at: Vec<Option<String>>,
}

#[derive(Debug, Clone)]
struct ClaudeCredentials {
    access_token: Option<String>,
    status: &'static str,
    message: Option<String>,
    subscription_type: Option<String>,
}

#[derive(Debug, Clone)]
struct CodexCredentials {
    access_token: Option<String>,
    account_id: Option<String>,
    status: &'static str,
    message: Option<String>,
}

fn env_url(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn parse_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|n| n as f64))
        .or_else(|| value.as_u64().map(|n| n as f64))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .filter(|n| n.is_finite())
}

fn reset_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => {
            let raw = n.as_i64()?;
            let secs = if raw > 1_000_000_000_000 {
                raw / 1000
            } else {
                raw
            };
            chrono::DateTime::from_timestamp(secs, 0).map(|dt| dt.to_rfc3339())
        }
        _ => None,
    }
}

fn reset_to_epoch(value: &Value) -> Option<i64> {
    match value {
        Value::String(s) => {
            chrono::DateTime::parse_from_rfc3339(s.trim())
                .ok()
                .map(|dt| dt.timestamp())
        }
        Value::Number(n) => {
            let raw = n.as_i64()?;
            Some(if raw > 1_000_000_000_000 {
                raw / 1000
            } else {
                raw
            })
        }
        _ => None,
    }
}

fn is_expired_value(value: &Value) -> bool {
    let now_secs = now_ts();
    match value {
        Value::Number(n) => n.as_i64().is_some_and(|raw| {
            let secs = if raw > 1_000_000_000_000 {
                raw / 1000
            } else {
                raw
            };
            secs < now_secs
        }),
        Value::String(s) => chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .is_some_and(|dt| dt.timestamp() < now_secs)
            || chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .is_some_and(|dt| dt.and_utc().timestamp() < now_secs),
        _ => false,
    }
}

fn infer_period_seconds(name: &str) -> i64 {
    match name {
        "five_hour" | "rolling" | "5h" => 5 * 3600,
        "seven_day" | "weekly" | "week" => 7 * 86_400,
        "30_day" | "monthly" | "month" => 30 * 86_400,
        _ if name.ends_with("_hour") => name
            .trim_end_matches("_hour")
            .parse::<i64>()
            .ok()
            .map(|n| n * 3600)
            .unwrap_or(0),
        _ if name.ends_with("_day") => name
            .trim_end_matches("_day")
            .parse::<i64>()
            .ok()
            .map(|n| n * 86_400)
            .unwrap_or(0),
        _ => 0,
    }
}

fn infer_reset_string(tier: &str, period: i64) -> Option<String> {
    match tier {
        "five_hour" => Some("5 小时".into()),
        "seven_day" => Some("本周".into()),
        "seven_day_fable" => Some("本周 · Fable".into()),
        "seven_day_opus" => Some("本周 · Opus".into()),
        "seven_day_sonnet" => Some("本周 · Sonnet".into()),
        "30_day" => Some("30 天".into()),
        _ => {
            if period > 0 {
                if period >= 86_400 {
                    Some(format!("{} 天", period / 86_400))
                } else {
                    Some(format!("{} 小时", period / 3600))
                }
            } else {
                None
            }
        }
    }
}

// ================================================================ 凭据读取

fn claude_credentials_path(claude_dir: &Path) -> PathBuf {
    claude_dir.join(".credentials.json")
}

fn parse_claude_credentials_json(content: &str) -> ClaudeCredentials {
    let parsed: Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(e) => {
            return ClaudeCredentials {
                access_token: None,
                status: "parse_error",
                message: Some(format!("凭据文件不是合法 JSON: {e}")),
                subscription_type: None,
            };
        }
    };
    let entry = parsed
        .get("claudeAiOauth")
        .or_else(|| parsed.get("claude.ai_oauth"));
    let Some(entry) = entry else {
        return ClaudeCredentials {
            access_token: None,
            status: "parse_error",
            message: Some("凭据缺少 claudeAiOauth".into()),
            subscription_type: None,
        };
    };
    let access_token = entry
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if access_token.is_none() {
        return ClaudeCredentials {
            access_token: None,
            status: "parse_error",
            message: Some("accessToken 为空或缺失".into()),
            subscription_type: None,
        };
    }
    let subscription_type = entry
        .get("subscriptionType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let expired = entry
        .get("expiresAt")
        .is_some_and(is_expired_value);
    if expired {
        let refresh_token = entry
            .get("refreshToken")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        let refresh_expired = entry
            .get("refreshTokenExpiresAt")
            .is_some_and(is_expired_value);
        if refresh_token && !refresh_expired {
            return ClaudeCredentials {
                access_token,
                status: "refresh_pending",
                message: Some("访问令牌已过期；Claude Code 下次运行时会自动刷新".into()),
                subscription_type,
            };
        }
        return ClaudeCredentials {
            access_token,
            status: "expired",
            message: Some("Claude Code 登录已过期，请重新登录".into()),
            subscription_type,
        };
    }
    ClaudeCredentials {
        access_token,
        status: "valid",
        message: None,
        subscription_type,
    }
}

fn read_claude_credentials(claude_dir: &Path) -> ClaudeCredentials {
    let path = claude_credentials_path(claude_dir);
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ClaudeCredentials {
                access_token: None,
                status: "not_found",
                message: Some("未找到 Claude Code 登录凭据（~/.claude/.credentials.json）".into()),
                subscription_type: None,
            };
        }
        Err(e) => {
            return ClaudeCredentials {
                access_token: None,
                status: "parse_error",
                message: Some(format!("读取 Claude Code 凭据失败: {e}")),
                subscription_type: None,
            };
        }
    };
    parse_claude_credentials_json(&content)
}

fn claude_profile_path(claude_dir: &Path) -> Option<PathBuf> {
    let mut candidates = vec![claude_dir.join(".claude.json")];
    if let Some(parent) = claude_dir.parent() {
        candidates.push(parent.join(".claude.json"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn claude_profile(claude_dir: &Path) -> Option<Value> {
    let path = claude_profile_path(claude_dir)?;
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn claude_plan_name(profile: Option<&Value>, subscription_type: Option<&str>) -> Option<String> {
    if let Some(name) = profile
        .and_then(|p| p.pointer("/oauthAccount/planDisplayName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(name.to_string());
    }
    let raw = subscription_type?.trim().to_ascii_lowercase();
    let label = match raw.as_str() {
        "pro" => "Claude Pro",
        "max" => "Claude Max",
        "team" => "Claude Team",
        "enterprise" => "Claude Enterprise",
        _ => return Some(subscription_type?.trim().to_string()),
    };
    Some(label.to_string())
}

/// Claude Code 曾经把 `/usage` 结果缓存进 `.claude.json` 的 `cachedUsageUtilization`。
/// 访问令牌过期且无法直接查询时，用它展示最近一次客户端读数（只认同一账号的资料）。
fn claude_cached_usage(profile: Option<&Value>) -> Option<(i64, Value)> {
    let profile = profile?;
    let cached = profile.get("cachedUsageUtilization")?;
    let cached_uuid = cached.get("accountUuid").and_then(Value::as_str)?;
    let profile_uuid = profile
        .pointer("/oauthAccount/accountUuid")
        .and_then(Value::as_str)?;
    if cached_uuid != profile_uuid {
        return None;
    }
    let fetched_at_ms = cached
        .get("fetchedAtMs")
        .and_then(parse_f64)
        .map(|v| v as i64)?;
    let utilization = cached.get("utilization")?.clone();
    utilization.is_object().then_some((fetched_at_ms / 1000, utilization))
}

fn parse_codex_auth_json(content: &str) -> CodexCredentials {
    let auth: Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(e) => {
            return CodexCredentials {
                access_token: None,
                account_id: None,
                status: "parse_error",
                message: Some(format!("Codex auth.json 不是合法 JSON: {e}")),
            };
        }
    };
    if auth.get("auth_mode").and_then(Value::as_str) != Some("chatgpt") {
        return CodexCredentials {
            access_token: None,
            account_id: None,
            status: "not_found",
            message: Some("Codex 未使用 ChatGPT 登录（仅 OAuth 模式支持额度查询）".into()),
        };
    }
    let Some(tokens) = auth.get("tokens") else {
        return CodexCredentials {
            access_token: None,
            account_id: None,
            status: "parse_error",
            message: Some("auth.json 缺少 tokens".into()),
        };
    };
    let access_token = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let Some(access_token) = access_token else {
        return CodexCredentials {
            access_token: None,
            account_id: None,
            status: "parse_error",
            message: Some("Codex access_token 为空或缺失".into()),
        };
    };
    let account_id = tokens
        .get("account_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    CodexCredentials {
        access_token: Some(access_token),
        account_id,
        status: "valid",
        message: None,
    }
}

fn read_codex_credentials(codex_dir: &Path) -> CodexCredentials {
    let path = codex_dir.join("auth.json");
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return CodexCredentials {
                access_token: None,
                account_id: None,
                status: "not_found",
                message: Some("未找到 Codex 登录凭据（~/.codex/auth.json）".into()),
            };
        }
        Err(e) => {
            return CodexCredentials {
                access_token: None,
                account_id: None,
                status: "parse_error",
                message: Some(format!("读取 Codex 凭据失败: {e}")),
            };
        }
    };
    parse_codex_auth_json(&content)
}

// ================================================================ 响应解析

/// 解析 Claude OAuth `/api/oauth/usage`：兼容顶层旧窗口、`limits[]` 模型专属周限额与 `extra_usage`。
pub fn parse_claude_quota(body: &Value) -> (Vec<OfficialTier>, Option<ExtraUsage>) {
    let mut tiers: Vec<OfficialTier> = Vec::new();
    for &name in CLAUDE_KNOWN_TIERS {
        if let Some(window) = body.get(name) {
            if let Some(tier) = parse_usage_window(name, window) {
                tiers.push(tier);
            }
        }
    }
    if let Some(obj) = body.as_object() {
        for (key, value) in obj {
            if key == "extra_usage" || key == "limits" || CLAUDE_KNOWN_TIERS.contains(&key.as_str())
            {
                continue;
            }
            if let Some(tier) = parse_usage_window(key, value) {
                tiers.push(tier);
            }
        }
    }
    let mut scoped_seen = std::collections::HashSet::new();
    if let Some(limits) = body.get("limits").and_then(Value::as_array) {
        for limit in limits {
            if limit.get("kind").and_then(Value::as_str) != Some("weekly_scoped")
                || limit.get("group").and_then(Value::as_str) != Some("weekly")
                || limit
                    .pointer("/scope/surface")
                    .is_some_and(|v| !v.is_null())
            {
                continue;
            }
            let Some(model) = limit
                .pointer("/scope/model/display_name")
                .and_then(Value::as_str)
            else {
                continue;
            };
            let tier_name = match model.trim().to_ascii_lowercase().as_str() {
                "fable" => "seven_day_fable",
                "opus" => "seven_day_opus",
                "sonnet" => "seven_day_sonnet",
                _ => continue,
            };
            let Some(percent) = limit.get("percent").and_then(parse_f64) else {
                continue;
            };
            if percent < 0.0 || !scoped_seen.insert(tier_name) {
                continue;
            }
            let tier = OfficialTier {
                name: tier_name.to_string(),
                utilization: percent,
                resets_at: limit.get("resets_at").and_then(reset_to_string),
                period_seconds: 7 * 86_400,
            };
            if let Some(existing) = tiers.iter_mut().find(|t| t.name == tier_name) {
                *existing = tier;
            } else {
                tiers.push(tier);
            }
        }
    }
    tiers.sort_by_key(|tier| {
        CLAUDE_KNOWN_TIERS
            .iter()
            .position(|&name| name == tier.name)
            .unwrap_or(CLAUDE_KNOWN_TIERS.len())
    });
    let extra_usage = body.get("extra_usage").and_then(|v| {
        if !v.is_object() {
            return None;
        }
        Some(ExtraUsage {
            is_enabled: v.get("is_enabled").and_then(Value::as_bool).unwrap_or(false),
            monthly_limit: v.get("monthly_limit").and_then(parse_f64),
            used_credits: v.get("used_credits").and_then(parse_f64),
            utilization: v.get("utilization").and_then(parse_f64),
            currency: v
                .get("currency")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    });
    (tiers, extra_usage)
}

fn parse_usage_window(name: &str, window: &Value) -> Option<OfficialTier> {
    let utilization = window.get("utilization").and_then(parse_f64)?;
    let resets_at = window.get("resets_at").and_then(reset_to_string);
    Some(OfficialTier {
        name: name.to_string(),
        utilization,
        resets_at,
        period_seconds: infer_period_seconds(name),
    })
}

/// Codex `/wham/usage` 套餐名，与 CC Switch / Codex `/status` 口径一致。
pub fn codex_plan_label(plan_type: &str) -> Option<String> {
    let plan = plan_type.trim().to_ascii_lowercase();
    let label = match plan.as_str() {
        "" | "unknown" => return None,
        "free" => "Free",
        "go" => "Go",
        "plus" => "Plus",
        "prolite" => "Pro 100",
        "pro" => "Pro 200",
        "promax" => "Pro 500",
        "team" | "self_serve_business_usage_based" => "Business",
        "self_serve_business_prolite" => "Business Premium",
        "edu" => "Edu",
        "edu_plus" => "Edu Plus",
        "edu_pro" => "Edu Pro",
        p if p == "business" || p == "ent26" || p.starts_with("enterprise") => "Enterprise",
        _ => return Some(title_case_words(&plan)),
    };
    Some(label.to_string())
}

fn title_case_words(raw: &str) -> String {
    raw.split(['_', '-', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_codex_credits_balance(credits: &Value) -> Option<f64> {
    if credits.get("has_credits").and_then(Value::as_bool) != Some(true)
        || credits.get("unlimited").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let balance = parse_f64(credits.get("balance")?)?;
    (balance > 0.0).then_some(balance)
}

/// 解析 Codex `/wham/usage`：主/次窗口百分比、重置时间、套餐名与 Credits 余额。
pub fn parse_codex_quota(body: &Value) -> (Vec<OfficialTier>, Option<f64>, Option<String>) {
    let mut tiers = Vec::new();
    if let Some(rate_limit) = body.get("rate_limit") {
        for window in [
            rate_limit.get("primary_window"),
            rate_limit.get("secondary_window"),
        ]
        .into_iter()
        .flatten()
        {
            let Some(used) = window.get("used_percent").and_then(parse_f64) else {
                continue;
            };
            let limit_seconds = window
                .get("limit_window_seconds")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0);
            let name = limit_seconds
                .map(codex_window_tier_name)
                .unwrap_or_else(|| "unknown".to_string());
            let period = limit_seconds.unwrap_or_else(|| infer_period_seconds(&name));
            let resets_at = if used == 0.0 {
                None
            } else {
                window
                    .get("reset_at")
                    .and_then(reset_to_string)
            };
            tiers.push(OfficialTier {
                name,
                utilization: used,
                resets_at,
                period_seconds: period,
            });
        }
    }
    let credits_balance = body.get("credits").and_then(parse_codex_credits_balance);
    let plan_name = body
        .get("plan_type")
        .and_then(Value::as_str)
        .and_then(codex_plan_label);
    (tiers, credits_balance, plan_name)
}

fn codex_window_tier_name(seconds: i64) -> String {
    match seconds {
        18_000 => "five_hour".to_string(),
        604_800 => "seven_day".to_string(),
        2_592_000 => "30_day".to_string(),
        s if s >= 86_400 && s % 86_400 == 0 => format!("{}_day", s / 86_400),
        s if s >= 3600 && s % 3600 == 0 => format!("{}_hour", s / 3600),
        _ => "unknown".to_string(),
    }
}

/// 解析 `/wham/rate-limit-reset-credits`：只数 `available` 且未过期的次数。
pub fn parse_codex_reset_credits(raw: &[u8], now: chrono::DateTime<chrono::Utc>) -> Option<ResetCredits> {
    let body: Value = serde_json::from_slice(raw).ok()?;
    let credits = body.get("credits")?.as_array()?;
    let mut expiries: Vec<Option<String>> = credits
        .iter()
        .filter(|credit| credit.get("status").and_then(Value::as_str) == Some("available"))
        .filter_map(|credit| match credit.get("expires_at").and_then(Value::as_str) {
            None => Some(None),
            Some(text) => match chrono::DateTime::parse_from_rfc3339(text) {
                Ok(at) => {
                    let at = at.with_timezone(&chrono::Utc);
                    (at > now).then_some(Some(at.to_rfc3339()))
                }
                Err(_) => Some(None),
            },
        })
        .collect();
    expiries.sort_by_key(|at| {
        (
            at.as_deref()
                .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                .is_none(),
            at.clone(),
        )
    });
    Some(ResetCredits {
        expires_at: expiries,
    })
}

fn tier_to_window(tier: &OfficialTier, now: i64) -> Value {
    let period = if tier.period_seconds > 0 {
        tier.period_seconds
    } else {
        infer_period_seconds(&tier.name)
    };
    let label = infer_reset_string(&tier.name, period).unwrap_or_else(|| tier.name.clone());
    let key = match tier.name.as_str() {
        "five_hour" => "rolling",
        "seven_day" => "weekly",
        "30_day" => "monthly",
        other => other,
    };
    let reset_at = tier.resets_at.as_deref().and_then(|text| {
        let value = json!(text);
        reset_to_epoch(&value)
    });
    let reset_in_seconds = if tier.utilization > 0.0 {
        reset_at.map(|r| (r - now).max(0))
    } else {
        None
    };
    json!({
        "key": key,
        "name": tier.name,
        "label": label,
        "percent": tier.utilization.clamp(0.0, 100.0),
        "period_seconds": period,
        "reset_at": reset_at,
        "resets_at": tier.resets_at,
        "reset_in_seconds": reset_in_seconds,
        "status": if tier.utilization >= 100.0 { "rate-limited" } else { "ok" },
        "source": "official",
    })
}

fn windows_of(tiers: &[OfficialTier], now: i64) -> Vec<Value> {
    tiers.iter().map(|t| tier_to_window(t, now)).collect()
}

// ================================================================ HTTP（沿用官方转发代理策略）

fn url_origin(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let host = rest.split('/').next().unwrap_or(rest);
        format!("{scheme}://{host}")
    } else {
        url.to_string()
    }
}

struct HttpResult {
    status: u16,
    body: Vec<u8>,
}

async fn official_get(
    network: &NetworkManager,
    url: &str,
    headers: &[(&str, String)],
    timeout_secs: u64,
) -> Result<HttpResult, String> {
    let base = url_origin(url);
    let mut path = network
        .ensure_proxy_preferred_path(&base)
        .await
        .map_err(|e| format!("官方网络路径不可用: {e}"))?;
    if path.decision.kind == "unavailable" {
        return Err(format!("官方网络路径不可用: {}", path.decision.reason));
    }
    let mut retried = false;
    loop {
        let mut req = path
            .client
            .get(url)
            .timeout(Duration::from_secs(timeout_secs.max(1)));
        for (name, value) in headers {
            req = req.header(*name, value.as_str());
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if !retried && matches!(status, 403 | 407 | 502 | 503 | 504) {
                    if let Some(alt) = network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.kind != path.decision.kind {
                            retried = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                network.note_success(&base, &path, ProxyPolicy::Proxy);
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|e| format!("读取官方响应失败: {e}"))?;
                return Ok(HttpResult {
                    status,
                    body: bytes.to_vec(),
                });
            }
            Err(e) => {
                if !retried {
                    if let Some(alt) = network
                        .handle_path_failure(&base, &path, ProxyPolicy::Proxy)
                        .await
                    {
                        if alt.decision.kind != path.decision.kind {
                            retried = true;
                            path = alt;
                            continue;
                        }
                    }
                }
                return Err(format!("官方用量接口请求失败: {e}"));
            }
        }
    }
}

fn api_error_message(status: u16, body: &[u8]) -> String {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        if let Some(message) = value
            .pointer("/error/message")
            .or_else(|| value.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("HTTP {status}: {}", message.chars().take(200).collect::<String>());
        }
    }
    format!("HTTP {status}")
}

// ================================================================ 单工具查询

fn base_item(tool: &str, label: &str, plan_name: Option<String>) -> Value {
    json!({
        "tool": tool,
        "label": label,
        "plan_name": plan_name,
        "credential_status": "not_found",
        "credential_message": Value::Null,
        "success": false,
        "error": Value::Null,
        "queried_at": Value::Null,
        "tiers": [],
        "windows": [],
        "extra_usage": Value::Null,
        "credits_balance": Value::Null,
        "reset_credits": Value::Null,
    })
}

async fn fetch_claude_item(
    network: &NetworkManager,
    claude_dir: &Path,
    now: i64,
) -> Value {
    let creds = read_claude_credentials(claude_dir);
    let profile = claude_profile(claude_dir);
    let plan_name = claude_plan_name(profile.as_ref(), creds.subscription_type.as_deref());
    let mut item = base_item("claude", "Claude Code", plan_name);
    item["credential_status"] = json!(creds.status);
    item["credential_message"] = json!(creds.message);
    if creds.status == "not_found" || creds.status == "parse_error" {
        return item;
    }
    let Some(token) = creds.access_token.as_deref() else {
        item["credential_status"] = json!("parse_error");
        item["credential_message"] = json!("Claude Code 访问令牌缺失");
        return item;
    };
    let url = env_url("TIERBEND_CLAUDE_USAGE_URL", CLAUDE_USAGE_URL);
    let headers = vec![
        ("Authorization", format!("Bearer {token}")),
        ("anthropic-beta", "oauth-2025-04-20".to_string()),
        ("Accept", "application/json".to_string()),
    ];
    match official_get(network, &url, &headers, 15).await {
        Ok(resp) if resp.status == 401 || resp.status == 403 => {
            if let Some((cached_at, utilization)) = claude_cached_usage(profile.as_ref()) {
                let (tiers, extra) = parse_claude_quota(&utilization);
                item["credential_status"] = json!("refresh_pending");
                item["credential_message"] =
                    json!("访问令牌待刷新；显示 Claude Code 最近缓存的额度");
                item["success"] = json!(true);
                item["queried_at"] = json!(cached_at);
                item["windows"] = json!(windows_of(&tiers, now));
                item["tiers"] = serde_json::to_value(&tiers).unwrap_or(json!([]));
                if let Some(extra) = extra {
                    item["extra_usage"] = serde_json::to_value(extra).unwrap_or(Value::Null);
                }
            } else {
                item["credential_status"] = json!("expired");
                item["credential_message"] = json!("Claude Code 登录已过期，请重新登录");
                item["error"] = json!(format!("认证失败（HTTP {}）", resp.status));
                item["queried_at"] = json!(now);
            }
            item
        }
        Ok(resp) if !(200..300).contains(&resp.status) => {
            item["error"] = json!(api_error_message(resp.status, &resp.body));
            item["queried_at"] = json!(now);
            if creds.status == "refresh_pending" {
                item["credential_status"] = json!("refresh_pending");
            } else if creds.status != "expired" {
                item["credential_status"] = json!("valid");
            }
            item
        }
        Ok(resp) => {
            let Ok(body) = serde_json::from_slice::<Value>(&resp.body) else {
                item["error"] = json!("官方用量接口返回非 JSON");
                item["queried_at"] = json!(now);
                return item;
            };
            let (tiers, extra) = parse_claude_quota(&body);
            item["credential_status"] = json!("valid");
            item["credential_message"] = Value::Null;
            item["success"] = json!(true);
            item["queried_at"] = json!(now);
            item["windows"] = json!(windows_of(&tiers, now));
            item["tiers"] = serde_json::to_value(&tiers).unwrap_or(json!([]));
            if let Some(extra) = extra {
                item["extra_usage"] = serde_json::to_value(extra).unwrap_or(Value::Null);
            }
            item
        }
        Err(e) => {
            item["error"] = json!(e);
            item["queried_at"] = json!(now);
            if creds.status == "refresh_pending" {
                item["credential_status"] = json!("refresh_pending");
            } else if creds.status == "valid" {
                item["credential_status"] = json!("valid");
            }
            item
        }
    }
}

async fn fetch_codex_item(network: &NetworkManager, codex_dir: &Path, now: i64) -> Value {
    let creds = read_codex_credentials(codex_dir);
    let mut item = base_item("codex", "ChatGPT", None);
    item["credential_status"] = json!(creds.status);
    item["credential_message"] = json!(creds.message);
    if creds.status == "not_found" || creds.status == "parse_error" {
        return item;
    }
    let Some(token) = creds.access_token.as_deref() else {
        item["credential_status"] = json!("parse_error");
        item["credential_message"] = json!("Codex 访问令牌缺失");
        return item;
    };
    let usage_url = env_url("TIERBEND_CODEX_USAGE_URL", CODEX_USAGE_URL);
    let reset_url = env_url("TIERBEND_CODEX_RESET_CREDITS_URL", CODEX_RESET_CREDITS_URL);
    let mut headers = vec![
        ("Authorization", format!("Bearer {token}")),
        ("User-Agent", "codex-cli".to_string()),
        ("Accept", "application/json".to_string()),
    ];
    if let Some(account_id) = creds.account_id.as_deref() {
        headers.push(("ChatGPT-Account-Id", account_id.to_string()));
    }
    let mut reset_headers = headers.clone();
    reset_headers.push(("OpenAI-Beta", "codex-1".to_string()));

    let (usage_res, reset_res) = tokio::join!(
        official_get(network, &usage_url, &headers, 15),
        official_get(network, &reset_url, &reset_headers, 8),
    );
    let reset_credits = reset_res
        .ok()
        .filter(|r| (200..300).contains(&r.status))
        .and_then(|r| parse_codex_reset_credits(&r.body, chrono::Utc::now()));

    match usage_res {
        Ok(resp) if resp.status == 401 || resp.status == 403 => {
            item["credential_status"] = json!("expired");
            item["credential_message"] = json!("ChatGPT 登录已过期，请重新登录 Codex");
            item["error"] = json!(format!("认证失败（HTTP {}）", resp.status));
            item["queried_at"] = json!(now);
            item
        }
        Ok(resp) if !(200..300).contains(&resp.status) => {
            item["credential_status"] = json!("valid");
            item["error"] = json!(api_error_message(resp.status, &resp.body));
            item["queried_at"] = json!(now);
            item
        }
        Ok(resp) => {
            let Ok(body) = serde_json::from_slice::<Value>(&resp.body) else {
                item["error"] = json!("官方用量接口返回非 JSON");
                item["queried_at"] = json!(now);
                return item;
            };
            let (tiers, credits, plan_name) = parse_codex_quota(&body);
            item["credential_status"] = json!("valid");
            item["credential_message"] = Value::Null;
            item["success"] = json!(true);
            item["queried_at"] = json!(now);
            item["plan_name"] = json!(plan_name);
            item["windows"] = json!(windows_of(&tiers, now));
            item["tiers"] = serde_json::to_value(&tiers).unwrap_or(json!([]));
            item["credits_balance"] = json!(credits);
            if let Some(reset_credits) = reset_credits {
                item["reset_credits"] =
                    serde_json::to_value(reset_credits).unwrap_or(Value::Null);
            }
            item
        }
        Err(e) => {
            item["credential_status"] = json!("valid");
            item["error"] = json!(e);
            item["queried_at"] = json!(now);
            item
        }
    }
}

// ================================================================ 聚合入口

fn comparison_for(store: &Store, apps: &[&str], now: i64) -> Value {
    let since = now - 7 * 86_400;
    let c = store.usage_comparison_since_apps(apps, since);
    let native_tokens = c.get("native_tokens").and_then(Value::as_u64).unwrap_or(0);
    let pool_tokens = c.get("pool_tokens").and_then(Value::as_u64).unwrap_or(0);
    let total = native_tokens.saturating_add(pool_tokens);
    json!({
        "days": 7,
        "since": since,
        "native_tokens": native_tokens,
        "native_requests": c.get("native_requests").cloned().unwrap_or(json!(0)),
        "pool_tokens": pool_tokens,
        "pool_requests": c.get("pool_requests").cloned().unwrap_or(json!(0)),
        "saved_tokens": pool_tokens,
        "saved_percent": if total > 0 { pool_tokens as f64 / total as f64 } else { 0.0 },
    })
}

/// 各时间窗口下按 Agent 分组的 Tierbend 模式用量：5 小时 / 日 / 周 / 月。
/// 同时输出按固定时间桶（5 小时/日按小时、周/月按天）的 `points` 时间序列，
/// 每个桶带全量合计与按 Agent 分组的官方/聚合 token，供用量页折线图使用。
pub fn tierbend_usage_windows(store: &Store, now: i64) -> Value {
    let windows = [
        ("5h", 5 * 3600_i64, 3600_i64),
        ("day", 86_400_i64, 3600_i64),
        ("week", 7 * 86_400_i64, 86_400_i64),
        ("month", 30 * 86_400_i64, 86_400_i64),
    ];
    let mut out = serde_json::Map::new();
    for (key, seconds, bucket_seconds) in windows {
        let bucket_count = ((seconds / bucket_seconds).max(1)) as usize;
        let last_end = ((now / bucket_seconds) + 1) * bucket_seconds;
        let start = last_end - seconds;
        let mut points: Vec<Value> = (0..bucket_count)
            .map(|i| {
                json!({
                    "ts": start + i as i64 * bucket_seconds,
                    "native_tokens": 0,
                    "pool_tokens": 0,
                    "agents": {},
                })
            })
            .collect();
        for row in store.usage_comparison_buckets_since(start, last_end, bucket_seconds) {
            let idx = row.get("bucket").and_then(Value::as_i64).unwrap_or(-1);
            if idx < 0 || idx as usize >= bucket_count {
                continue;
            }
            let app = row.get("app").and_then(Value::as_str).unwrap_or("");
            let native = row.get("native_tokens").and_then(Value::as_i64).unwrap_or(0);
            let native_req = row.get("native_requests").and_then(Value::as_i64).unwrap_or(0);
            let pool = row.get("pool_tokens").and_then(Value::as_i64).unwrap_or(0);
            let pool_req = row.get("pool_requests").and_then(Value::as_i64).unwrap_or(0);
            let point = &mut points[idx as usize];
            point["native_tokens"] = json!(point["native_tokens"].as_i64().unwrap_or(0) + native);
            point["pool_tokens"] = json!(point["pool_tokens"].as_i64().unwrap_or(0) + pool);
            if let Some(agents) = point["agents"].as_object_mut() {
                let entry = agents.entry(app.to_string()).or_insert_with(|| {
                    json!({
                        "native_tokens": 0,
                        "native_requests": 0,
                        "pool_tokens": 0,
                        "pool_requests": 0,
                    })
                });
                entry["native_tokens"] = json!(entry["native_tokens"].as_i64().unwrap_or(0) + native);
                entry["native_requests"] = json!(entry["native_requests"].as_i64().unwrap_or(0) + native_req);
                entry["pool_tokens"] = json!(entry["pool_tokens"].as_i64().unwrap_or(0) + pool);
                entry["pool_requests"] = json!(entry["pool_requests"].as_i64().unwrap_or(0) + pool_req);
            }
        }
        out.insert(
            key.to_string(),
            json!({
                "since": start,
                "bucket_seconds": bucket_seconds,
                "start_ts": start,
                "end_ts": last_end,
                "agents": store.usage_comparison_by_app_since(start),
                "points": points,
            }),
        );
    }
    Value::Object(out)
}

/// 返回官方订阅额度页数据：Codex/ChatGPT 与 Claude Code 两项，各自附带近 7 天
/// Tierbend 模式用量：主 Agent 官方原生模型与子 Agent 聚合模型用量对比；
/// 以及按 Agent 分组、可按 5 小时 / 日 / 周 / 月切换的柱状图数据。
pub async fn official_quota_payload(
    agents: &AgentRuntime,
    network: &NetworkManager,
    store: &Store,
    now: i64,
) -> Value {
    let claude_dir = agents.claude_config_dir();
    let codex_dir = agents.codex_config_dir();
    let (mut codex_item, mut claude_item) = tokio::join!(
        fetch_codex_item(network, &codex_dir, now),
        fetch_claude_item(network, &claude_dir, now),
    );
    codex_item["comparison"] = comparison_for(store, &["Codex"], now);
    claude_item["comparison"] = comparison_for(store, &["Claude Code", "Claude Desktop"], now);
    json!({
        "generated_at": now,
        "comparison_days": 7,
        "items": [codex_item, claude_item],
        "tierbend_usage": tierbend_usage_windows(store, now),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_tiers_scoped_limits_extra_usage_and_unknown_windows() {
        let body = json!({
            "five_hour": {"utilization": 12.5, "resets_at": "2026-12-19T10:00:00Z"},
            "seven_day": {"utilization": 40.0, "resets_at": "2026-12-25T00:00:00Z"},
            "seven_day_opus": {"utilization": 5.0},
            "future_window": {"utilization": 3.0, "resets_at": "2026-12-25T00:00:00Z"},
            "limits": [
                {"kind": "weekly_scoped", "group": "weekly", "percent": 22.0,
                 "resets_at": "2026-12-25T00:00:00Z", "scope": {"model": {"display_name": "Fable"}}},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 99.0,
                 "scope": {"model": {"display_name": "Opus"}}},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 88.0,
                 "scope": {"surface": "agent", "model": {"display_name": "Sonnet"}}}
            ],
            "extra_usage": {"is_enabled": true, "monthly_limit": 50.0, "used_credits": 3.5,
                            "utilization": 7.0, "currency": "USD"}
        });
        let (tiers, extra) = parse_claude_quota(&body);
        let names: Vec<&str> = tiers.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["five_hour", "seven_day", "seven_day_fable", "seven_day_opus", "future_window"]);
        assert_eq!(tiers[0].period_seconds, 18_000);
        assert_eq!(tiers[1].period_seconds, 604_800);
        assert_eq!(tiers[2].utilization, 22.0);
        assert_eq!(tiers[3].utilization, 99.0);
        assert_eq!(tiers[4].resets_at.as_deref(), Some("2026-12-25T00:00:00Z"));
        let extra = extra.unwrap();
        assert!(extra.is_enabled);
        assert_eq!(extra.monthly_limit, Some(50.0));
        assert_eq!(extra.used_credits, Some(3.5));
        assert_eq!(extra.currency.as_deref(), Some("USD"));
    }

    #[test]
    fn parses_codex_usage_plan_credits_and_window_names() {
        let body = json!({
            "plan_type": "self_serve_business_prolite",
            "rate_limit": {
                "primary_window": {"used_percent": 17.0, "limit_window_seconds": 18000, "reset_at": 1798761600},
                "secondary_window": {"used_percent": 0.0, "limit_window_seconds": 604800, "reset_at": 1798761600}
            },
            "credits": {"has_credits": true, "unlimited": false, "balance": "62500"}
        });
        let (tiers, credits, plan) = parse_codex_quota(&body);
        assert_eq!(plan.as_deref(), Some("Business Premium"));
        assert_eq!(tiers.len(), 2);
        assert_eq!(tiers[0].name, "five_hour");
        assert_eq!(tiers[0].period_seconds, 18_000);
        assert_eq!(tiers[0].utilization, 17.0);
        assert!(tiers[0].resets_at.is_some());
        assert_eq!(tiers[1].name, "seven_day");
        assert!(tiers[1].resets_at.is_none(), "0% hides placeholder reset");
        assert_eq!(credits, Some(62500.0));

        let free = json!({
            "plan_type": "free",
            "rate_limit": {"primary_window": {"used_percent": 2.0, "limit_window_seconds": 2592000, "reset_at": 1798761600}}
        });
        let (tiers, credits, plan) = parse_codex_quota(&free);
        assert_eq!(plan.as_deref(), Some("Free"));
        assert_eq!(tiers[0].name, "30_day");
        assert_eq!(tiers[0].period_seconds, 2_592_000);
        assert_eq!(credits, None);
    }

    #[test]
    fn parses_codex_reset_credits_sorts_and_drops_expired() {
        let raw = br#"{"credits":[
            {"status":"available","expires_at":"2026-12-20T00:00:00Z"},
            {"status":"used","expires_at":"2026-12-19T00:00:00Z"},
            {"status":"available","expires_at":"2026-12-01T00:00:00Z"},
            {"status":"available"}
        ]}"#;
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-19T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let out = parse_codex_reset_credits(raw, now).unwrap();
        assert_eq!(
            out.expires_at,
            vec![Some("2026-12-20T00:00:00+00:00".to_string()), None]
        );
    }

    #[test]
    fn parses_credentials_statuses_without_leaking_tokens() {
        let valid = parse_claude_credentials_json(
            r#"{"claudeAiOauth":{"accessToken":"secret-token","expiresAt":4102444800000,"refreshToken":"r","subscriptionType":"max"}}"#,
        );
        assert_eq!(valid.status, "valid");
        assert!(valid.access_token.is_some());
        assert_eq!(valid.subscription_type.as_deref(), Some("max"));

        let pending = parse_claude_credentials_json(
            r#"{"claude.ai_oauth":{"accessToken":"old","expiresAt":1,"refreshToken":"r","refreshTokenExpiresAt":4102444800000}}"#,
        );
        assert_eq!(pending.status, "refresh_pending");

        let expired = parse_claude_credentials_json(
            r#"{"claudeAiOauth":{"accessToken":"old","expiresAt":1}}"#,
        );
        assert_eq!(expired.status, "expired");

        let codex = parse_codex_auth_json(
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"tok","account_id":"acct"}}"#,
        );
        assert_eq!(codex.status, "valid");
        assert_eq!(codex.account_id.as_deref(), Some("acct"));
        let api_key = parse_codex_auth_json(r#"{"auth_mode":"apikey","OPENAI_API_KEY":"k"}"#);
        assert_eq!(api_key.status, "not_found");
    }

    #[test]
    fn builds_ui_windows_with_period_reset_and_source() {
        let tiers = vec![
            OfficialTier {
                name: "five_hour".into(),
                utilization: 25.0,
                resets_at: Some("2026-12-19T15:00:00Z".into()),
                period_seconds: 18_000,
            },
            OfficialTier {
                name: "seven_day_fable".into(),
                utilization: 10.0,
                resets_at: None,
                period_seconds: 604_800,
            },
        ];
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-19T12:00:00Z")
            .unwrap()
            .timestamp();
        let windows = windows_of(&tiers, now);
        assert_eq!(windows[0]["key"], "rolling");
        assert_eq!(windows[0]["label"], "5 小时");
        assert_eq!(windows[0]["percent"], 25.0);
        assert_eq!(windows[0]["reset_in_seconds"], 10_800);
        assert_eq!(windows[0]["source"], "official");
        assert_eq!(windows[1]["label"], "本周 · Fable");
        assert_eq!(windows[1]["reset_in_seconds"], Value::Null);
    }
}
