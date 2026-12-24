//! YAML 配置解析、环境变量解析与校验。
//!
//! 设计原则：网络代理与额度配置都可按供应商/账号覆盖；不在运行时依赖 CC Switch。

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0}")]
    Message(String),
}

fn default_host() -> String {
    "127.0.0.1".into()
}
fn default_port() -> u16 {
    15722
}
fn default_db() -> String {
    "tierbend.db".into()
}
fn default_max_inflight() -> usize {
    512
}
fn default_max_body_mb() -> usize {
    16
}
fn default_max_inflight_mb() -> usize {
    256
}
fn default_idle_timeout() -> u64 {
    75
}
fn default_max_concurrency() -> usize {
    3
}
fn one_f64() -> f64 {
    1.0
}
fn true_default() -> bool {
    true
}
fn default_strategy() -> String {
    "tiered".into()
}
fn default_max_attempts() -> usize {
    3
}
fn default_queue_timeout() -> f64 {
    120.0
}
fn default_sticky_wait() -> f64 {
    8.0
}
fn default_cooldown() -> f64 {
    300.0
}
fn default_quota_cooldown() -> f64 {
    1800.0
}
fn default_retry_after_cap() -> f64 {
    3600.0
}
fn default_retry_status() -> Vec<u16> {
    vec![429, 500, 502, 503, 504]
}
fn default_disable_status() -> Vec<u16> {
    vec![401]
}
fn default_stream_idle_timeout() -> u64 {
    180
}
fn default_max_tokens_param() -> String {
    "max_tokens".into()
}
fn default_affinity_by() -> Vec<String> {
    vec![
        "x-pool-agent".into(),
        "x-opencode-session".into(),
        "body:metadata.agent".into(),
        "body:prompt_cache_key".into(),
    ]
}
fn default_affinity_ttl() -> i64 {
    21600
}
fn default_compact_headers() -> Vec<String> {
    vec!["x-pool-compact".into()]
}
fn default_compact_paths() -> Vec<String> {
    vec!["metadata.compact".into(), "compact".into()]
}
fn default_compact_prompts() -> Vec<String> {
    vec![
        "detailed but concise summary of our conversation".into(),
        "summarize the conversation above".into(),
        "continuation summary".into(),
    ]
}
fn default_pending_ttl() -> i64 {
    600
}
fn default_hard_floor() -> f64 {
    0.02
}
fn default_quota_period() -> i64 {
    604_800
}
fn default_probe_timeout() -> f64 {
    2.5
}
fn default_failure_probe_debounce() -> u64 {
    5
}
fn default_probe_ports() -> Vec<u16> {
    vec![7890, 7897, 10809, 10808, 2080, 7891]
}
fn default_price_input() -> f64 {
    1.0
}
fn default_price_output() -> f64 {
    3.0
}
fn default_price_cache_read() -> f64 {
    0.1
}
fn default_price_cache_create() -> f64 {
    1.25
}
fn default_pricing_unit() -> String {
    "归一化额度点".into()
}
fn default_currency() -> String {
    "USD".into()
}
fn default_currency_symbol() -> String {
    "$".into()
}
fn default_retention_days() -> i64 {
    30
}


#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub client_keys: Vec<String>,
    #[serde(default)]
    pub dashboard_token: String,
    #[serde(default = "default_db")]
    pub db_path: String,
    #[serde(default = "default_max_inflight")]
    pub max_inflight: usize,
    #[serde(default = "default_max_body_mb")]
    pub max_body_mb: usize,
    #[serde(default = "default_max_inflight_mb")]
    pub max_inflight_mb: usize,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_seconds: u64,
    #[serde(default)]
    pub log_level: String,
    /// 默认模型别名（未指定时取 routes 的第一个）
    #[serde(default)]
    pub default_model: Option<String>,
    /// 默认聚合对外展示/注入的模型名（默认从默认模型别名去掉 -v版本 后缀）
    #[serde(default)]
    pub default_model_name: Option<String>,
    /// 请求日志留存天数；0 表示永久保留
    #[serde(default = "default_retention_days")]
    pub log_retention_days: i64,
    /// 界面语言：auto（跟随系统）/ zh / en
    #[serde(default = "crate::i18n::default_language")]
    pub language: String,
    /// 客户端密钥是否来自自动生成/本地密钥文件（不写入 config.yaml）
    #[serde(skip)]
    pub client_key_auto: bool,
    /// 面板口令是否来自自动生成/本地密钥文件
    #[serde(skip)]
    pub dashboard_token_auto: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            client_keys: Vec::new(),
            dashboard_token: String::new(),
            db_path: default_db(),
            max_inflight: default_max_inflight(),
            max_body_mb: default_max_body_mb(),
            max_inflight_mb: default_max_inflight_mb(),
            idle_timeout_seconds: default_idle_timeout(),
            log_level: String::new(),
            default_model: None,
            default_model_name: None,
            log_retention_days: default_retention_days(),
            language: crate::i18n::default_language(),
            client_key_auto: false,
            dashboard_token_auto: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    Pace,
    Equal,
}

impl Default for SyncMode {
    fn default() -> Self {
        SyncMode::Pace
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BelowFloor {
    Reject,
    Emergency,
}

impl Default for BelowFloor {
    fn default() -> Self {
        BelowFloor::Reject
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct QuotaPolicyConfig {
    #[serde(default = "default_hard_floor")]
    pub hard_floor: f64,
    #[serde(default = "true_default")]
    pub free_first: bool,
    #[serde(default)]
    pub below_floor: BelowFloor,
    #[serde(default)]
    pub sync: SyncMode,
}

impl Default for QuotaPolicyConfig {
    fn default() -> Self {
        Self {
            hard_floor: default_hard_floor(),
            free_first: true,
            below_floor: BelowFloor::Reject,
            sync: SyncMode::Pace,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PoolConfig {
    #[serde(default = "default_strategy")]
    pub strategy: String,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: usize,
    #[serde(default = "default_queue_timeout")]
    pub queue_timeout_seconds: f64,
    #[serde(default = "default_sticky_wait")]
    pub sticky_wait_seconds: f64,
    #[serde(default = "default_cooldown")]
    pub cooldown_seconds: f64,
    #[serde(default = "default_quota_cooldown")]
    pub quota_cooldown_seconds: f64,
    #[serde(default = "default_retry_after_cap")]
    pub retry_after_cap: f64,
    #[serde(default = "true_default")]
    pub respect_retry_after: bool,
    #[serde(default = "default_retry_status")]
    pub retry_status: Vec<u16>,
    #[serde(default = "default_disable_status")]
    pub disable_status: Vec<u16>,
    #[serde(default = "default_stream_idle_timeout")]
    pub stream_idle_timeout_seconds: u64,
    #[serde(default)]
    pub quota: QuotaPolicyConfig,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            strategy: default_strategy(),
            max_attempts: default_max_attempts(),
            queue_timeout_seconds: default_queue_timeout(),
            sticky_wait_seconds: default_sticky_wait(),
            cooldown_seconds: default_cooldown(),
            quota_cooldown_seconds: default_quota_cooldown(),
            retry_after_cap: default_retry_after_cap(),
            respect_retry_after: true,
            retry_status: default_retry_status(),
            disable_status: default_disable_status(),
            stream_idle_timeout_seconds: default_stream_idle_timeout(),
            quota: QuotaPolicyConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    Auto,
    Manual,
    Off,
}

impl Default for NetworkMode {
    fn default() -> Self {
        NetworkMode::Auto
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProxySettings {
    #[serde(default)]
    pub mode: NetworkMode,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub candidates: Vec<String>,
    #[serde(default = "default_probe_ports")]
    pub ports: Vec<u16>,
    /// 代理探测目标：经代理发起一次真实 HTTP 请求，只验证代理能否正常转发流量。
    #[serde(default)]
    pub probe_url: Option<String>,
    /// 失败触发的自动探测去抖窗口（秒）：避免 Agent 自动重试或并发失败造成探测风暴；
    /// 0 表示不去抖，手动检测始终不受限。
    #[serde(default = "default_failure_probe_debounce")]
    pub failure_probe_debounce_seconds: u64,
    #[serde(default = "default_probe_timeout")]
    pub probe_timeout_seconds: f64,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            mode: NetworkMode::Auto,
            url: None,
            candidates: Vec::new(),
            ports: default_probe_ports(),
            probe_url: None,
            failure_probe_debounce_seconds: default_failure_probe_debounce(),
            probe_timeout_seconds: default_probe_timeout(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct NetworkConfig {
    #[serde(default)]
    pub proxy: ProxySettings,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ProxyPolicy {
    Auto,
    Direct,
    Proxy,
}

impl Default for ProxyPolicy {
    fn default() -> Self {
        ProxyPolicy::Auto
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CompactConfig {
    #[serde(default = "true_default")]
    pub enabled: bool,
    #[serde(default = "default_compact_headers")]
    pub headers: Vec<String>,
    #[serde(default = "default_compact_paths")]
    pub body_paths: Vec<String>,
    #[serde(default = "default_compact_prompts")]
    pub prompts: Vec<String>,
    #[serde(default = "true_default")]
    pub respect_map: bool,
    #[serde(default = "default_pending_ttl")]
    pub pending_ttl_seconds: i64,
}

impl Default for CompactConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            headers: default_compact_headers(),
            body_paths: default_compact_paths(),
            prompts: default_compact_prompts(),
            respect_map: true,
            pending_ttl_seconds: default_pending_ttl(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AffinityConfig {
    #[serde(default = "default_affinity_by")]
    pub by: Vec<String>,
    #[serde(default)]
    pub map: IndexMap<String, String>,
    #[serde(default = "default_affinity_ttl")]
    pub ttl_seconds: i64,
    #[serde(default)]
    pub compact: CompactConfig,
}

impl Default for AffinityConfig {
    fn default() -> Self {
        Self {
            by: default_affinity_by(),
            map: IndexMap::new(),
            ttl_seconds: default_affinity_ttl(),
            compact: CompactConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PricingRates {
    #[serde(default = "default_price_input")]
    pub input_per_million: f64,
    #[serde(default = "default_price_output")]
    pub output_per_million: f64,
    #[serde(default = "default_price_cache_read")]
    pub cache_read_per_million: f64,
    #[serde(default = "default_price_cache_create")]
    pub cache_create_per_million: f64,
}

impl Default for PricingRates {
    fn default() -> Self {
        Self {
            input_per_million: default_price_input(),
            output_per_million: default_price_output(),
            cache_read_per_million: default_price_cache_read(),
            cache_create_per_million: default_price_cache_create(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PricingConfig {
    #[serde(default = "default_pricing_unit")]
    pub unit: String,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default = "default_currency_symbol")]
    pub currency_symbol: String,
    #[serde(default)]
    pub default: PricingRates,
    #[serde(default)]
    pub models: IndexMap<String, PricingRates>,
}

impl Default for PricingConfig {
    fn default() -> Self {
        Self {
            unit: default_pricing_unit(),
            currency: default_currency(),
            currency_symbol: default_currency_symbol(),
            default: PricingRates::default(),
            models: IndexMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct QuotaConfig {
    pub limit: f64,
    #[serde(default = "default_quota_period")]
    pub period_seconds: i64,
    #[serde(default)]
    pub reset_at: Option<String>,
    #[serde(default)]
    pub initial_k: Option<f64>,
    #[serde(default)]
    pub hard_floor: Option<f64>,
    #[serde(default)]
    pub model_multipliers: IndexMap<String, f64>,
    #[serde(default)]
    pub settle_seconds: i64,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RateLimitConfig {
    #[serde(default)]
    pub rpm: Option<f64>,
    #[serde(default)]
    pub tpm: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountConfig {
    pub name: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default = "one_f64")]
    pub weight: f64,
    #[serde(default)]
    pub proxy: Option<ProxyPolicy>,
    #[serde(default)]
    pub quota: Option<QuotaConfig>,
    #[serde(default)]
    pub rate_limit: Option<RateLimitConfig>,
    #[serde(skip)]
    pub key_source: String,
    #[serde(skip)]
    pub resolved_key: String,
    #[serde(skip)]
    pub display_key: String,
}

impl AccountConfig {
    pub fn has_key(&self) -> bool {
        !self.resolved_key.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    pub name: String,
    pub wire: Wire,
    pub base_url: String,
    /// 可选：套餐额度/用量查询接口（如 OpenCode Go 的 usage 端点；留空时按已知供应商自动识别）
    #[serde(default)]
    pub usage_url: Option<String>,
    #[serde(default)]
    pub auth: AuthKind,
    #[serde(default)]
    pub headers: IndexMap<String, String>,
    #[serde(default)]
    pub forward_headers: Vec<String>,
    #[serde(default = "true_default")]
    pub supports_reasoning_effort: bool,
    /// 上游原生思考强度档位（canonical: none/minimal/low/medium/high/xhigh/max/ultra）；
    /// 空表示 supports_reasoning_effort 为真时原样透传客户端档位。
    #[serde(default)]
    pub reasoning_effort_levels: Vec<String>,
    /// 无法匹配客户端档位时回退的默认思考强度；留空时按档位自动选（high，否则最高档）。
    #[serde(default)]
    pub default_reasoning_effort: Option<String>,
    #[serde(default = "default_max_tokens_param")]
    pub max_tokens_param: String,
    /// 计费方式：plan（套餐）/ balance（余额）；留空按供应商地址自动识别。
    /// OpenCode Go（套餐）与 OpenCode Zen（余额）共用 OpenCode 预设族时用该字段区分。
    #[serde(default)]
    pub billing_mode: Option<String>,
    #[serde(default)]
    pub proxy: Option<ProxyPolicy>,
    #[serde(default = "true_default")]
    pub input_includes_cache: bool,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub accounts: Vec<AccountConfig>,
}

/// 思考强度档位 canonical 顺序（从低到高）。
pub const REASONING_EFFORT_LEVELS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

/// assets/config/presets.yaml 内置预设的思考强度档位（嵌入二进制，运行期与外部文件解耦）。
const PRESETS_YAML: &str = include_str!("../../assets/config/presets.yaml");

/// 按供应商预设 id/名称查 assets/config/presets.yaml 声明的 `reasoning_effort_levels`。
pub fn preset_reasoning_levels(id_or_name: &str) -> Option<Vec<String>> {
    static CACHE: std::sync::OnceLock<Vec<(String, String, Vec<String>)>> = std::sync::OnceLock::new();
    let table = CACHE.get_or_init(|| {
        let list: Vec<serde_yaml::Value> = serde_yaml::from_str(PRESETS_YAML).unwrap_or_default();
        let mut out = Vec::new();
        for p in list {
            let get = |key: &str| {
                p.get(key)
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_default()
            };
            let id = get("id");
            let name = get("name");
            let levels: Vec<String> = p
                .get("reasoning_effort_levels")
                .and_then(|v| v.as_sequence())
                .map(|seq| {
                    seq.iter()
                        .filter_map(|x| x.as_str())
                        .map(|s| s.to_string())
                        .collect()
                })
                .unwrap_or_default();
            let levels = normalize_reasoning_effort_levels(&levels);
            if !levels.is_empty() {
                out.push((id, name, levels));
            }
        }
        out
    });
    let needle = id_or_name.trim().to_ascii_lowercase();
    table
        .iter()
        .find(|(id, name, _)| !needle.is_empty() && (*id == needle || *name == needle))
        .map(|(_, _, levels)| levels.clone())
}

pub fn canonical_reasoning_effort(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Some("none"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        "ultra" => Some("ultra"),
        _ => None,
    }
}

pub fn reasoning_effort_rank(effort: &str) -> Option<u8> {
    REASONING_EFFORT_LEVELS
        .iter()
        .position(|level| *level == effort.trim().to_ascii_lowercase().as_str())
        .map(|idx| idx as u8)
}

/// 规整档位列表：只保留 canonical 值，按 canonical 从低到高排序并去重。
pub fn normalize_reasoning_effort_levels(levels: &[String]) -> Vec<String> {
    REASONING_EFFORT_LEVELS
        .iter()
        .filter(|level| {
            levels
                .iter()
                .any(|raw| raw.trim().eq_ignore_ascii_case(level))
        })
        .map(|level| level.to_string())
        .collect()
}

impl ProviderConfig {
    pub fn url(&self) -> String {
        self.base_url.trim_end_matches('/').to_string()
    }

    /// 有效计费方式：显式 `billing_mode` 优先；OpenCode 地址按端点推断
    /// （`/zen/go`、`/inference/go` 为套餐 plan，其余 opencode.ai 地址为余额 balance）。
    pub fn effective_billing_mode(&self) -> Option<&'static str> {
        if let Some(raw) = self.billing_mode.as_deref() {
            match raw.trim().to_ascii_lowercase().as_str() {
                "plan" | "subscription" | "套餐" => return Some("plan"),
                "balance" | "payg" | "pay-as-you-go" | "余额" => return Some("balance"),
                _ => {}
            }
        }
        let base = self.base_url.to_ascii_lowercase();
        if base.contains("opencode.ai") {
            if base.contains("/zen/go") || base.contains("/inference/go") {
                return Some("plan");
            }
            return Some("balance");
        }
        None
    }

    /// 上游声明的有效思考档位：优先供应商显式声明；未声明时按 preset/名称
    /// 回落 assets/config/presets.yaml 的预设档位（例如 OpenCode Go 的 low/high/max）。
    pub fn effective_reasoning_levels(&self) -> Vec<String> {
        if !self.supports_reasoning_effort {
            return Vec::new();
        }
        let explicit = normalize_reasoning_effort_levels(&self.reasoning_effort_levels);
        if !explicit.is_empty() {
            return explicit;
        }
        let lookup = self
            .preset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.name.as_str())
            .to_ascii_lowercase();
        preset_reasoning_levels(&lookup).unwrap_or_default()
    }

    /// 默认思考档位：显式配置优先（需在声明档位内，否则忽略），其次 high，最后取最高档。
    pub fn default_reasoning_effort(&self) -> Option<String> {
        if !self.supports_reasoning_effort {
            return None;
        }
        let levels = self.effective_reasoning_levels();
        let explicit = self
            .default_reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(canonical_reasoning_effort)
            .map(str::to_string)
            .filter(|d| levels.is_empty() || levels.iter().any(|l| l == d));
        if explicit.is_some() {
            return explicit;
        }
        if levels.is_empty() {
            return Some("high".to_string());
        }
        if levels.iter().any(|l| l == "high") {
            Some("high".to_string())
        } else {
            levels.last().cloned()
        }
    }

    /// 把客户端请求的思考强度映射到该供应商声明的上游原生档位：
    /// - 不支持思考强度：返回 None（不发送）；
    /// - 显式关闭（off/disabled/none）：仅当原生档位包含 none 时返回 none，否则不发送；
    /// - 未声明档位：canonical 后原样透传；
    /// - 已声明档位：取不低于请求档位的最近原生档位，超出最高档位取最高档位；
    /// - 客户端别名（enabled/on/adaptive）按 high 处理；无法识别的档位自动回退默认档位。
    pub fn clamp_reasoning_effort(&self, requested: &str) -> Option<String> {
        if !self.supports_reasoning_effort {
            return None;
        }
        let raw = requested.trim().to_ascii_lowercase();
        if raw.is_empty() {
            return None;
        }
        let levels = self.effective_reasoning_levels();
        if matches!(raw.as_str(), "off" | "disabled" | "none") {
            return if levels.is_empty() || levels.iter().any(|level| level == "none") {
                Some("none".to_string())
            } else {
                None
            };
        }
        let canonical = match raw.as_str() {
            "enabled" | "on" | "adaptive" => Some("high"),
            _ => canonical_reasoning_effort(&raw),
        };
        let Some(canonical) = canonical else {
            // 客户端档位与后端字段对不上：不丢弃请求，回退默认思考档位。
            return self.default_reasoning_effort();
        };
        if levels.is_empty() {
            // 未声明原生档位：保持原有行为，原样透传客户端档位。
            return Some(canonical.to_string());
        }
        let Some(requested_rank) = reasoning_effort_rank(canonical) else {
            return self.default_reasoning_effort();
        };
        let mut candidates: Vec<(u8, &String)> = levels
            .iter()
            .filter_map(|level| reasoning_effort_rank(level).map(|rank| (rank, level)))
            .collect();
        candidates.sort_by_key(|(rank, _)| *rank);
        candidates
            .iter()
            .find(|(rank, _)| *rank >= requested_rank)
            .or_else(|| candidates.last())
            .map(|(_, level)| (*level).clone())
            .or_else(|| self.default_reasoning_effort())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RouteTarget {
    pub provider: String,
    pub upstream_model: String,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "one_f64")]
    pub weight: f64,
}

fn default_priority() -> i32 {
    1
}

#[derive(Debug, Clone)]
pub struct Route {
    pub alias: String,
    pub targets: Vec<RouteTarget>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Wire {
    Responses,
    Chat,
}

impl Wire {
    pub fn as_str(&self) -> &'static str {
        match self {
            Wire::Responses => "responses",
            Wire::Chat => "chat",
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AuthKind {
    Bearer,
    #[serde(rename = "x-api-key")]
    XApiKey,
    None,
}

impl Default for AuthKind {
    fn default() -> Self {
        AuthKind::Bearer
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Responses,
    Anthropic,
    Chat,
}

impl Protocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Protocol::Responses => "responses",
            Protocol::Anthropic => "anthropic",
            Protocol::Chat => "chat",
        }
    }
}

fn default_live_base_ttl() -> i64 {
    300
}
fn default_live_urgent_ttl() -> i64 {
    60
}
fn default_live_min_probe_interval() -> i64 {
    30
}
fn default_live_failure_backoff() -> i64 {
    30
}
fn default_live_failure_backoff_max() -> i64 {
    600
}
fn default_live_probe_timeout() -> f64 {
    6.0
}
fn default_live_probes_per_minute() -> u32 {
    30
}
fn default_live_urgent_reset_seconds() -> i64 {
    900
}

/// 实时套餐额度探测的节流与缓存设置。
#[derive(Debug, Clone, Deserialize)]
pub struct QuotaLiveConfig {
    /// 正常状态下额度快照的有效期（秒）
    #[serde(default = "default_live_base_ttl")]
    pub base_ttl_seconds: i64,
    /// 接近额度阈值/重置时间时的有效期（秒）
    #[serde(default = "default_live_urgent_ttl")]
    pub urgent_ttl_seconds: i64,
    /// 同一账号两次探测的最小间隔（秒）
    #[serde(default = "default_live_min_probe_interval")]
    pub min_probe_interval_seconds: i64,
    /// 探测失败后的初始退避（秒）
    #[serde(default = "default_live_failure_backoff")]
    pub failure_backoff_seconds: i64,
    /// 探测失败退避上限（秒）
    #[serde(default = "default_live_failure_backoff_max")]
    pub failure_backoff_max_seconds: i64,
    /// 单次探测超时（秒）
    #[serde(default = "default_live_probe_timeout")]
    pub probe_timeout_seconds: f64,
    /// 全局每分钟最多探测次数
    #[serde(default = "default_live_probes_per_minute")]
    pub probes_per_minute: u32,
    /// 距离窗口重置不超过该秒数时进入紧急刷新节奏
    #[serde(default = "default_live_urgent_reset_seconds")]
    pub urgent_reset_seconds: i64,
}

impl Default for QuotaLiveConfig {
    fn default() -> Self {
        Self {
            base_ttl_seconds: default_live_base_ttl(),
            urgent_ttl_seconds: default_live_urgent_ttl(),
            min_probe_interval_seconds: default_live_min_probe_interval(),
            failure_backoff_seconds: default_live_failure_backoff(),
            failure_backoff_max_seconds: default_live_failure_backoff_max(),
            probe_timeout_seconds: default_live_probe_timeout(),
            probes_per_minute: default_live_probes_per_minute(),
            urgent_reset_seconds: default_live_urgent_reset_seconds(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AggregationConfig {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub providers: Vec<String>,
    /// 按供应商筛选进入该聚合的账号；未出现该供应商键表示包含其全部账号。
    #[serde(default)]
    pub accounts: IndexMap<String, Vec<String>>,
    /// 该聚合默认模型的对外名称；空时从默认模型别名去掉 -v版本 后缀。
    #[serde(default)]
    pub default_model_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawConfig {
    #[serde(default)]
    server: ServerConfig,
    #[serde(default)]
    pool: PoolConfig,
    #[serde(default)]
    network: NetworkConfig,
    #[serde(default)]
    affinity: AffinityConfig,
    #[serde(default)]
    pricing: PricingConfig,
    #[serde(default)]
    quota_live: QuotaLiveConfig,
    #[serde(default)]
    providers: Vec<ProviderConfig>,
    #[serde(default)]
    routes: IndexMap<String, Vec<RouteTarget>>,
    #[serde(default)]
    aggregations: IndexMap<String, AggregationConfig>,
    /// Claude 官方原生模型名覆盖（sonnet/opus/fable/haiku → 具体官方 ID）。
    /// 可选；不配置时按聚合里出现的同类官方模型或内置默认自动推导。
    #[serde(default)]
    claude_official_models: IndexMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub path: PathBuf,
    pub server: ServerConfig,
    pub pool: PoolConfig,
    pub network: NetworkConfig,
    pub affinity: AffinityConfig,
    pub pricing: PricingConfig,
    pub quota_live: QuotaLiveConfig,
    pub providers: IndexMap<String, ProviderConfig>,
    pub routes: IndexMap<String, Route>,
    pub aggregations: IndexMap<String, AggregationConfig>,
    pub claude_official_models: IndexMap<String, String>,
}

impl Config {
    pub fn route(&self, alias: &str) -> Option<&Route> {
        self.routes.get(alias)
    }

    pub fn default_route_model(&self) -> Option<&str> {
        if let Some(m) = self.server.default_model.as_deref() {
            if self.routes.contains_key(m) {
                return Some(m);
            }
        }
        self.routes.keys().next().map(|s| s.as_str())
    }

    pub fn is_default_aggregation(id: &str) -> bool {
        id.is_empty() || id.eq_ignore_ascii_case("all")
    }

    pub fn aggregation_exists(&self, id: &str) -> bool {
        Self::is_default_aggregation(id) || self.aggregations.contains_key(id)
    }

    /// 聚合包含的供应商；默认聚合（all/空）包含当前全部供应商。
    pub fn aggregation_providers(&self, id: Option<&str>) -> Vec<String> {
        match id {
            Some(id) if !Self::is_default_aggregation(id) => self
                .aggregations
                .get(id)
                .map(|a| a.providers.clone())
                .unwrap_or_default(),
            _ => self.providers.keys().cloned().collect(),
        }
    }

    /// 聚合允许参与调度的账号集合；None 表示不限制（默认聚合或未知作用域）。
    pub fn aggregation_allowed_accounts(&self, id: Option<&str>) -> Option<HashSet<String>> {
        let Some(id) = id.filter(|id| !Self::is_default_aggregation(id)) else {
            return None;
        };
        let agg = self.aggregations.get(id)?;
        let mut out = HashSet::new();
        for pname in &agg.providers {
            let Some(provider) = self.providers.get(pname) else {
                continue;
            };
            let filter = agg.accounts.get(pname);
            for acc in &provider.accounts {
                if filter
                    .map(|list| list.iter().any(|x| x == &acc.name))
                    .unwrap_or(true)
                {
                    out.insert(acc.name.clone());
                }
            }
        }
        Some(out)
    }

    /// 聚合实际可用的账号名（按供应商与账号配置顺序）。
    pub fn aggregation_accounts(&self, id: Option<&str>) -> Vec<String> {
        let allowed = self.aggregation_allowed_accounts(id);
        let providers = self.aggregation_providers(id);
        let mut out = Vec::new();
        for pname in providers {
            if let Some(provider) = self.providers.get(&pname) {
                for acc in &provider.accounts {
                    if allowed
                        .as_ref()
                        .map(|set| set.contains(&acc.name))
                        .unwrap_or(true)
                    {
                        out.push(acc.name.clone());
                    }
                }
            }
        }
        out
    }

    /// 某聚合下可见的路由：自定义聚合只保留选中供应商的候选目标。
    pub fn route_for_aggregation(&self, alias: &str, id: Option<&str>) -> Option<Route> {
        let route = self.routes.get(alias)?;
        match id {
            Some(id) if !Self::is_default_aggregation(id) => {
                let agg = self.aggregations.get(id)?;
                let selected: HashSet<&str> = agg.providers.iter().map(String::as_str).collect();
                let targets: Vec<RouteTarget> = route
                    .targets
                    .iter()
                    .filter(|t| selected.contains(t.provider.as_str()))
                    .cloned()
                    .collect();
                if targets.is_empty() {
                    None
                } else {
                    Some(Route {
                        alias: route.alias.clone(),
                        targets,
                    })
                }
            }
            _ => Some(route.clone()),
        }
    }

    pub fn aggregation_models(&self, id: Option<&str>) -> Vec<String> {
        self.routes
            .keys()
            .filter(|alias| self.route_for_aggregation(alias, id).is_some())
            .cloned()
            .collect()
    }

    pub fn aggregation_default_model(&self, id: Option<&str>) -> Option<String> {
        let models = self.aggregation_models(id);
        if let Some(dm) = self.server.default_model.as_deref() {
            if models.iter().any(|m| m == dm) {
                return Some(dm.to_string());
            }
        }
        models.into_iter().next()
    }

    /// 对外展示/注入的默认模型名；优先手改名称，否则去掉 `-v4.1-flash` 这类版本后缀。
    pub fn aggregation_default_model_name(&self, id: Option<&str>) -> Option<String> {
        let actual = self.aggregation_default_model(id)?;
        let custom = match id {
            Some(id) if !Self::is_default_aggregation(id) => self
                .aggregations
                .get(id)
                .and_then(|a| a.default_model_name.as_deref()),
            _ => self.server.default_model_name.as_deref(),
        }
        .map(str::trim)
        .filter(|s| !s.is_empty());
        let candidate = custom
            .map(str::to_string)
            .unwrap_or_else(|| default_model_display_name(&actual));
        let models = self.aggregation_models(id);
        if candidate != actual
            && models
                .iter()
                .any(|m| m != &actual && m.as_str() == candidate)
        {
            return Some(actual);
        }
        Some(candidate)
    }

    /// 某聚合对外发布的模型列表：默认路由换成可读/自定义默认模型名。
    pub fn aggregation_models_external(&self, id: Option<&str>) -> Vec<String> {
        let actual = self.aggregation_models(id);
        let Some(actual_default) = self.aggregation_default_model(id) else {
            return actual;
        };
        let Some(display) = self.aggregation_default_model_name(id) else {
            return actual;
        };
        if display == actual_default {
            return actual;
        }
        actual
            .into_iter()
            .map(|m| {
                if m == actual_default {
                    display.clone()
                } else {
                    m
                }
            })
            .collect()
    }

    /// 把对外模型名（默认模型的可读名/手改名）解析回真实路由别名。
    pub fn resolve_model_name(&self, model: &str, id: Option<&str>) -> String {
        let m = model.trim();
        if self.route_for_aggregation(m, id).is_some() {
            return m.to_string();
        }
        if let (Some(actual), Some(display)) = (
            self.aggregation_default_model(id),
            self.aggregation_default_model_name(id),
        ) {
            if display == m {
                return actual;
            }
        }
        m.to_string()
    }

    pub fn price_for(&self, alias: &str, upstream_model: &str) -> &PricingRates {
        self.pricing
            .models
            .get(alias)
            .or_else(|| self.pricing.models.get(upstream_model))
            .unwrap_or(&self.pricing.default)
    }

    pub fn find_account(&self, name: &str) -> Option<(&ProviderConfig, &AccountConfig)> {
        for provider in self.providers.values() {
            if let Some(account) = provider.accounts.iter().find(|a| a.name == name) {
                return Some((provider, account));
            }
        }
        None
    }
}

/// 默认模型名默认去掉 `-v<版本>...` 后缀（deepseek-v4.1-flash → deepseek），
/// 无该模式时保持原别名不变。
fn default_model_display_name(alias: &str) -> String {
    let lower = alias.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(pos) = lower[search..].find("-v") {
        let idx = search + pos;
        if lower[idx + 2..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
        {
            let base = alias[..idx].trim_end_matches(['-', '_']);
            if !base.is_empty() {
                return base.to_string();
            }
        }
        search = idx + 2;
    }
    alias.to_string()
}

fn expand_env(text: &str) -> String {
    let re = Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").unwrap();
    re.replace_all(text, |caps: &regex::Captures| {
        env::var(&caps[1]).unwrap_or_default()
    })
    .into_owned()
}

fn load_env_file(path: &Path) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let mut val = v.trim().to_string();
            if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
            {
                val = val[1..val.len() - 1].to_string();
            }
            if !key.is_empty() && env::var(key).is_err() {
                env::set_var(key, val);
            }
        }
    }
}

/// 判断是否是示例/占位密钥或口令；自动替换为随机值。
fn is_placeholder_secret(value: &str) -> bool {
    let l = value.trim().to_lowercase();
    l.is_empty()
        || l.contains("please-change")
        || l.contains("change-me")
        || l.contains("changeme")
        || l.contains("replace-me")
        || l.contains("your-key")
        || l.contains("your_key")
        || l.contains("your-token")
        || l.contains("sk-local-pool")
        || l.contains("sk-tierbend-local")
}

/// 校验额度/用量探测地址：仅允许 https，或回环地址上的 http（本地 mock/自建服务）。
pub fn validate_usage_url(raw: &str) -> Result<(), String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(());
    }
    let url = reqwest::Url::parse(raw).map_err(|e| format!("usage_url 不是合法 URL: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("usage_url 不允许包含用户名或密码".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "usage_url 缺少主机名".to_string())?
        .to_ascii_lowercase();
    let loopback = matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]");
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        "http" => Err(format!(
            "usage_url 使用明文 http 只允许本机回环地址，远端请使用 https: {raw}"
        )),
        other => Err(format!(
            "usage_url 不支持协议 {other}（仅允许 https，或回环地址的 http）"
        )),
    }
}

fn secret_sidecar_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join(".tierbend")
        .join("secrets.json")
}

/// 空值或占位符的客户端密钥/面板口令自动替换为随机值，并持久化到
/// `<配置目录>/.tierbend/secrets.json`（不修改 config.yaml，后续启动复用）。
fn ensure_runtime_secrets(config_path: &Path, server: &mut ServerConfig) {
    server.client_keys = server
        .client_keys
        .drain(..)
        .map(|k| k.trim().to_string())
        .filter(|k| !is_placeholder_secret(k))
        .collect();
    let need_key = server.client_keys.is_empty();
    let need_token = is_placeholder_secret(&server.dashboard_token);
    if !need_key && !need_token {
        server.dashboard_token = server.dashboard_token.trim().to_string();
        return;
    }
    let sidecar_path = secret_sidecar_path(config_path);
    let mut sidecar = fs::read_to_string(&sidecar_path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    let existing_key = sidecar
        .get("client_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !is_placeholder_secret(s))
        .map(str::to_string);
    let existing_token = sidecar
        .get("dashboard_token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !is_placeholder_secret(s))
        .map(str::to_string);
    let mut changed = false;
    if need_key {
        let key = existing_key
            .unwrap_or_else(|| format!("sk-tb-{}", uuid::Uuid::new_v4().simple()));
        sidecar["client_key"] = serde_json::Value::String(key.clone());
        server.client_keys = vec![key];
        server.client_key_auto = true;
        changed = true;
    }
    if need_token {
        let token = existing_token
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        sidecar["dashboard_token"] = serde_json::Value::String(token.clone());
        server.dashboard_token = token;
        server.dashboard_token_auto = true;
        changed = true;
    } else {
        server.dashboard_token = server.dashboard_token.trim().to_string();
    }
    if changed {
        if let Some(parent) = sidecar_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&sidecar) {
            if fs::write(&sidecar_path, text).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&sidecar_path, fs::Permissions::from_mode(0o600));
                }
            }
        }
    }
}

fn mask_key(key: &str) -> String {
    if key.is_empty() {
        return "(空)".into();
    }
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 10 {
        let prefix: String = chars.iter().take(2).collect();
        return format!("{prefix}***");
    }
    let prefix: String = chars.iter().take(6).collect();
    let suffix: String = chars.iter().skip(chars.len() - 3).collect();
    format!("{prefix}…{suffix}")
}

pub fn load(path: impl AsRef<Path>) -> Result<Config, ConfigError> {
    let path = path.as_ref();
    let text = fs::read_to_string(path)
        .map_err(|e| ConfigError::Message(format!("读取配置 {} 失败: {e}", path.display())))?;
    load_with_text(path, &text)
}

pub fn load_with_text(path: &Path, text: &str) -> Result<Config, ConfigError> {
    // 读取同目录的 .env / keys.env（不覆盖已有进程环境变量）
    if let Some(parent) = path.parent() {
        load_env_file(&parent.join("keys.env"));
        load_env_file(&parent.join(".env"));
    }

    let doc: serde_yaml::Value = serde_yaml::from_str(&text)
        .map_err(|e| ConfigError::Message(format!("YAML 解析失败: {e}")))?;
    // 可选 env_file（字符串或列表）：相对路径按配置文件所在目录解析
    if let Some(parent) = path.parent() {
        let env_files: Vec<String> = match doc.get("env_file") {
            Some(serde_yaml::Value::String(s)) => vec![s.clone()],
            Some(serde_yaml::Value::Sequence(list)) => list
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        };
        for ef in env_files {
            let p = Path::new(&ef);
            let resolved = if p.is_absolute() {
                p.to_path_buf()
            } else {
                parent.join(p)
            };
            load_env_file(&resolved);
        }
    }

    let raw: RawConfig = serde_yaml::from_value(doc)
        .map_err(|e| ConfigError::Message(format!("YAML 解析失败: {e}")))?;

    let mut server = raw.server;
    server.host = if server.host.trim().is_empty() {
        default_host()
    } else {
        server.host.trim().to_string()
    };
    server.client_keys = server
        .client_keys
        .into_iter()
        .map(|k| expand_env(&k).trim().to_string())
        .filter(|k| !k.is_empty())
        .collect();
    server.dashboard_token = expand_env(&server.dashboard_token);
    if server.log_retention_days < 0 {
        server.log_retention_days = 0;
    }
    server.language = crate::i18n::normalize_setting(&server.language);
    ensure_runtime_secrets(path, &mut server);

    let mut providers: IndexMap<String, ProviderConfig> = IndexMap::new();
    let mut account_names: HashSet<String> = HashSet::new();
    for mut p in raw.providers {
        p.name = p.name.trim().to_string();
        if p.name.is_empty() {
            return Err(ConfigError::Message("provider 缺少 name".into()));
        }
        if providers.contains_key(&p.name) {
            return Err(ConfigError::Message(format!("供应商名字重复: {}", p.name)));
        }
        p.base_url = expand_env(p.base_url.trim()).trim_end_matches('/').to_string();
        p.billing_mode = p
            .billing_mode
            .map(|m| expand_env(m.trim()).to_ascii_lowercase())
            .and_then(|m| match m.as_str() {
                "plan" | "subscription" | "套餐" => Some("plan".to_string()),
                "balance" | "payg" | "pay-as-you-go" | "余额" => Some("balance".to_string()),
                _ => None,
            });
        p.reasoning_effort_levels = normalize_reasoning_effort_levels(&p.reasoning_effort_levels);
        p.default_reasoning_effort = p
            .default_reasoning_effort
            .map(|d| expand_env(d.trim()).to_ascii_lowercase())
            .filter(|d| canonical_reasoning_effort(d).is_some());
        p.usage_url = p
            .usage_url
            .map(|u| expand_env(u.trim()).trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        if let Some(u) = p.usage_url.as_deref() {
            validate_usage_url(u).map_err(|e| {
                ConfigError::Message(format!("供应商 {} 的 {e}", p.name))
            })?;
        }
        if p.base_url.is_empty() {
            return Err(ConfigError::Message(format!(
                "供应商 {} 缺少 base_url",
                p.name
            )));
        }
        if p.accounts.is_empty() {
            return Err(ConfigError::Message(format!(
                "供应商 {} 至少需要一个账号",
                p.name
            )));
        }
        for (_k, v) in p.headers.iter_mut() {
            *v = expand_env(v);
        }
        for acc in p.accounts.iter_mut() {
            acc.name = acc.name.trim().to_string();
            if acc.name.is_empty() {
                return Err(ConfigError::Message(format!(
                    "供应商 {} 有账号缺少 name",
                    p.name
                )));
            }
            if !account_names.insert(acc.name.clone()) {
                return Err(ConfigError::Message(format!("账号名重复: {}", acc.name)));
            }
            if acc.max_concurrency == 0 {
                acc.max_concurrency = 1;
            }
            let mut key = String::new();
            let mut source = "未配置".to_string();
            if let Some(k) = acc.api_key.as_ref() {
                let expanded = expand_env(k).trim().to_string();
                if !expanded.is_empty() {
                    key = expanded;
                    source = format!("config ({})", path.display());
                }
            }
            if key.is_empty() {
                if let Some(var) = acc.api_key_env.as_ref() {
                    let var = var.trim();
                    if !var.is_empty() {
                        if let Ok(v) = env::var(var) {
                            let v = v.trim().to_string();
                            if !v.is_empty() {
                                key = v;
                                source = format!("env:{var}");
                            } else {
                                source = format!("env:{var} (空)");
                            }
                        } else {
                            source = format!("env:{var} (未设置)");
                        }
                    }
                }
            }
            acc.display_key = mask_key(&key);
            acc.resolved_key = key;
            acc.key_source = source;
            if let Some(q) = acc.quota.as_mut() {
                if !q.limit.is_finite() || q.limit <= 0.0 {
                    return Err(ConfigError::Message(format!(
                        "账号 {} 的 quota.limit 必须大于 0",
                        acc.name
                    )));
                }
                if q.period_seconds <= 0 {
                    return Err(ConfigError::Message(format!(
                        "账号 {} 的 quota.period_seconds 必须大于 0",
                        acc.name
                    )));
                }
                if let Some(reset) = q.reset_at.as_ref() {
                    chrono::DateTime::parse_from_rfc3339(reset).map_err(|e| {
                        ConfigError::Message(format!(
                            "账号 {} 的 quota.reset_at 不是合法 RFC3339 时间: {e}",
                            acc.name
                        ))
                    })?;
                }
                if let Some(rl) = acc.rate_limit.as_ref() {
                    for (name, value) in [("rpm", rl.rpm), ("tpm", rl.tpm)] {
                        if let Some(v) = value {
                            if !v.is_finite() || v <= 0.0 {
                                return Err(ConfigError::Message(format!(
                                    "账号 {} 的 rate_limit.{name} 必须大于 0",
                                    acc.name
                                )));
                            }
                        }
                    }
                }
            }
        }
        providers.insert(p.name.clone(), p);
    }

    let mut routes: IndexMap<String, Route> = IndexMap::new();
    for (alias, targets) in raw.routes {
        let alias = alias.trim().to_string();
        if alias.is_empty() {
            continue;
        }
        if targets.is_empty() {
            return Err(ConfigError::Message(format!(
                "路由 {alias} 至少需要一个候选"
            )));
        }
        for t in &targets {
            if !providers.contains_key(&t.provider) {
                return Err(ConfigError::Message(format!(
                    "路由 {alias} 引用了未定义的供应商 {}",
                    t.provider
                )));
            }
            if t.upstream_model.trim().is_empty() {
                return Err(ConfigError::Message(format!(
                    "路由 {alias} 的 provider {} 缺少 upstream_model",
                    t.provider
                )));
            }
        }
        routes.insert(
            alias.clone(),
            Route {
                alias,
                targets,
            },
        );
    }
    if routes.is_empty() {
        return Err(ConfigError::Message("routes 不能为空".into()));
    }

    let mut aggregations: IndexMap<String, AggregationConfig> = IndexMap::new();
    for (raw_id, mut agg) in raw.aggregations {
        let id = raw_id.trim().to_string();
        if id.is_empty()
            || id.eq_ignore_ascii_case("all")
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(ConfigError::Message(format!(
                "聚合 id 不合法或与默认聚合冲突: {raw_id}（仅支持字母、数字、下划线、连字符）"
            )));
        }
        let name = agg.name.trim().to_string();
        agg.name = if name.is_empty() { id.clone() } else { name };
        let mut seen = HashSet::new();
        let mut clean = Vec::new();
        for p in agg.providers.drain(..) {
            let p = p.trim().to_string();
            if p.is_empty() {
                continue;
            }
            if !providers.contains_key(&p) {
                return Err(ConfigError::Message(format!(
                    "聚合 {id} 引用了未定义的供应商: {p}"
                )));
            }
            if seen.insert(p.clone()) {
                clean.push(p);
            }
        }
        if clean.is_empty() {
            return Err(ConfigError::Message(format!(
                "聚合 {id} 至少需要选择一个供应商"
            )));
        }
        agg.providers = clean.clone();
        let selected: HashSet<String> = clean.into_iter().collect();
        let mut clean_accounts: IndexMap<String, Vec<String>> = IndexMap::new();
        for (raw_provider, raw_names) in std::mem::take(&mut agg.accounts) {
            let pname = raw_provider.trim().to_string();
            if pname.is_empty() {
                continue;
            }
            if !selected.contains(&pname) {
                return Err(ConfigError::Message(format!(
                    "聚合 {id} 的 accounts 引用了未选中的供应商: {pname}"
                )));
            }
            let Some(provider) = providers.get(&pname) else {
                return Err(ConfigError::Message(format!(
                    "聚合 {id} 的 accounts 引用了未定义的供应商: {pname}"
                )));
            };
            let mut names: Vec<String> = Vec::new();
            for raw_name in raw_names {
                let aname = raw_name.trim().to_string();
                if aname.is_empty() || names.iter().any(|x| x == &aname) {
                    continue;
                }
                if !provider.accounts.iter().any(|a| a.name == aname) {
                    return Err(ConfigError::Message(format!(
                        "聚合 {id} 引用了供应商 {pname} 下不存在的账号: {aname}"
                    )));
                }
                names.push(aname);
            }
            if names.is_empty() {
                return Err(ConfigError::Message(format!(
                    "聚合 {id} 的供应商 {pname} 至少需要保留一个账号；如不包含该供应商请从 providers 移除"
                )));
            }
            if names.len() == provider.accounts.len() {
                // 等于全部账号时不写覆盖项，保持“跟随供应商账号”语义。
                continue;
            }
            clean_accounts.insert(pname, names);
        }
        agg.accounts = clean_accounts;
        agg.default_model_name = agg
            .default_model_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        aggregations.insert(id, agg);
    }

    if let Some(dm) = server.default_model.as_deref() {
        let dm = dm.trim();
        if !dm.is_empty() && !routes.contains_key(dm) {
            return Err(ConfigError::Message(format!(
                "server.default_model 引用了未配置的路由模型: {dm}"
            )));
        }
        if dm.is_empty() {
            server.default_model = None;
        } else {
            server.default_model = Some(dm.to_string());
        }
    }
    server.default_model_name = server
        .default_model_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(Config {
        path: path.to_path_buf(),
        server,
        pool: raw.pool,
        network: raw.network,
        affinity: raw.affinity,
        pricing: raw.pricing,
        quota_live: raw.quota_live,
        providers,
        routes,
        aggregations,
        claude_official_models: raw.claude_official_models,
    })
}

/// 供运行期解析 `${VAR}` 之外的会话占位符。
pub fn env_or_empty(name: &str) -> String {
    env::var(name).unwrap_or_default()
}

/// 兼容 Windows 路径规范化。
pub fn resolve_db_path(cfg: &Config) -> PathBuf {
    let raw = Path::new(&cfg.server.db_path);
    if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        cfg.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(raw)
    }
}

/// 路由摘要（测试/调试）。
pub fn route_provider_map(cfg: &Config) -> HashMap<String, Vec<String>> {
    cfg.routes
        .iter()
        .map(|(alias, r)| {
            (
                alias.clone(),
                r.targets.iter().map(|t| t.provider.clone()).collect(),
            )
        })
        .collect()
}
