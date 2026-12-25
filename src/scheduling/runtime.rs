//! 账号运行时：并发槽、限速桶、亲和绑定、上下文压缩、故障冷却与额度感知调度。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::{
    AccountConfig, AuthKind, BelowFloor, Config, ProxyPolicy, ProviderConfig, QuotaConfig, Route,
    RouteTarget, SyncMode,
};
use crate::quota_live::LiveWindow;
use crate::store::{now_f64, now_ts, AccountStateRow, Store};

#[derive(Debug, Clone)]
struct RateBucket {
    capacity: f64,
    tokens: f64,
    refill_per_sec: f64,
    last: Instant,
}

impl RateBucket {
    fn new(capacity: f64) -> Self {
        Self {
            capacity,
            tokens: capacity,
            refill_per_sec: capacity / 60.0,
            last: Instant::now(),
        }
    }

    fn refilled(&self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        (self.tokens + elapsed * self.refill_per_sec).min(self.capacity)
    }

    fn can_take(&self, need: f64, now: Instant) -> bool {
        self.refilled(now) + 1e-9 >= need
    }

    fn take(&mut self, need: f64, now: Instant) -> bool {
        self.tokens = self.refilled(now);
        self.last = now;
        if self.tokens + 1e-9 < need {
            return false;
        }
        self.tokens -= need;
        true
    }

    fn adjust(&mut self, delta: f64, now: Instant) {
        self.tokens = (self.refilled(now) + delta).clamp(0.0, self.capacity);
        self.last = now;
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaSnapshot {
    pub metered: bool,
    pub label: String,
    pub unit: String,
    pub limit_raw: f64,
    pub period_seconds: i64,
    pub cycle_start: i64,
    pub cycle_end: i64,
    pub reset_in_seconds: i64,
    pub weighted_used: f64,
    pub k: f64,
    pub samples: i64,
    pub calibrated: bool,
    pub residual: f64,
    pub limit_normalized: f64,
    pub used_normalized: f64,
    pub remaining_normalized: f64,
    pub used_ratio: f64,
    pub remaining_ratio: f64,
    pub time_progress: f64,
    pub deficit: f64,
    pub hard_floor: f64,
    pub zone: String,
    pub source: String,
    pub below_floor: String,
    pub sync: String,
}

pub fn quota_cycle(q: &QuotaConfig, now: i64) -> (i64, i64) {
    let period = q.period_seconds.max(1);
    let end = if let Some(reset_at) = q.reset_at.as_deref() {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(reset_at) {
            let mut anchor = dt.timestamp();
            while anchor <= now {
                anchor += period;
            }
            anchor
        } else {
            ((now / period) + 1) * period
        }
    } else {
        ((now / period) + 1) * period
    };
    (end - period, end)
}

pub fn compute_quota_snapshot(
    cfg: &Config,
    store: &Store,
    account: &str,
    q: &QuotaConfig,
    now: i64,
) -> QuotaSnapshot {
    let policy = &cfg.pool.quota;
    let (start, end) = quota_cycle(q, now);
    let period = (end - start).max(1);
    let cal = store.get_calibration(account);
    let k = cal
        .as_ref()
        .map(|c| c.k)
        .filter(|k| k.is_finite() && *k > 0.0)
        .unwrap_or_else(|| q.initial_k.unwrap_or(1.0).max(1e-9));
    let samples = cal.as_ref().map(|c| c.samples).unwrap_or(0);
    let residual = cal.as_ref().map(|c| c.residual).unwrap_or(0.0);
    let weighted_used = store.weighted_units_between(account, start, end);
    let used_raw_equiv = k * weighted_used;
    let used_ratio = if q.limit > 0.0 {
        (used_raw_equiv / q.limit).max(0.0)
    } else {
        0.0
    };
    let remaining_ratio = (1.0 - used_ratio).clamp(0.0, 1.0);
    let limit_normalized = q.limit / k;
    let remaining_normalized = (limit_normalized - weighted_used).max(0.0);
    let time_progress = (((now - start) as f64) / (period as f64)).clamp(0.0, 1.0);
    let deficit = match policy.sync {
        SyncMode::Pace => time_progress - used_ratio,
        SyncMode::Equal => -used_ratio,
    };
    let hard = q.hard_floor.unwrap_or(policy.hard_floor);
    let zone = if remaining_ratio <= hard {
        "hard"
    } else {
        "normal"
    };
    QuotaSnapshot {
        metered: true,
        label: q.label.clone().unwrap_or_else(|| "套餐额度".into()),
        unit: cfg.pricing.unit.clone(),
        limit_raw: q.limit,
        period_seconds: q.period_seconds,
        cycle_start: start,
        cycle_end: end,
        reset_in_seconds: (end - now).max(0),
        weighted_used,
        k,
        samples,
        calibrated: samples >= 1,
        residual,
        limit_normalized,
        used_normalized: weighted_used,
        remaining_normalized,
        used_ratio,
        remaining_ratio,
        time_progress,
        deficit,
        hard_floor: hard,
        zone: zone.into(),
        source: "本地 token 加权 + 周期预算（可观测校准）".into(),
        below_floor: match policy.below_floor {
            BelowFloor::Reject => "reject".into(),
            BelowFloor::Emergency => "emergency".into(),
        },
        sync: match policy.sync {
            SyncMode::Pace => "pace".into(),
            SyncMode::Equal => "equal".into(),
        },
    }
}

#[derive(Debug)]
pub struct AccountRuntime {
    pub name: String,
    pub provider: String,
    pub account: AccountConfig,
    pub max_concurrency: usize,
    pub weight: f64,
    pub active: usize,
    pub disabled: bool,
    pub disabled_reason: String,
    pub cooldown_until: f64,
    pub cooldown_reason: String,
    pub last_error: String,
    pub failures: i64,
    pub last_used: f64,
    pub served: u64,
    rpm: Option<RateBucket>,
    tpm: Option<RateBucket>,
}

impl AccountRuntime {
    fn new(provider: &ProviderConfig, account: AccountConfig) -> Self {
        let missing_key = provider.auth != AuthKind::None && !account.has_key();
        let (disabled, disabled_reason) = if missing_key {
            (
                true,
                format!("未配置密钥（{}）", account.key_source),
            )
        } else {
            (false, String::new())
        };
        let rpm = account
            .rate_limit
            .as_ref()
            .and_then(|r| r.rpm)
            .map(RateBucket::new);
        let tpm = account
            .rate_limit
            .as_ref()
            .and_then(|r| r.tpm)
            .map(RateBucket::new);
        Self {
            name: account.name.clone(),
            provider: provider.name.clone(),
            max_concurrency: account.max_concurrency.max(1),
            weight: account.weight.max(0.01),
            account,
            active: 0,
            disabled,
            disabled_reason,
            cooldown_until: 0.0,
            cooldown_reason: String::new(),
            last_error: String::new(),
            failures: 0,
            last_used: 0.0,
            served: 0,
            rpm,
            tpm,
        }
    }

    pub fn healthy(&self, now_wall: f64) -> bool {
        !self.disabled && self.cooldown_until <= now_wall
    }

    pub fn state_label(&self, now_wall: f64) -> &'static str {
        if self.disabled {
            "disabled"
        } else if self.cooldown_until > now_wall {
            "cooldown"
        } else if self.active > self.max_concurrency {
            "overflow"
        } else if self.active >= self.max_concurrency {
            "busy"
        } else if self.active > 0 {
            "working"
        } else {
            "idle"
        }
    }

    fn rate_can_take(&self, est_tokens: f64, now: Instant) -> bool {
        if let Some(b) = &self.rpm {
            if !b.can_take(1.0, now) {
                return false;
            }
        }
        if let Some(b) = &self.tpm {
            if !b.can_take(est_tokens, now) {
                return false;
            }
        }
        true
    }

    fn rate_take(&mut self, est_tokens: f64, now: Instant) -> bool {
        if let Some(b) = &mut self.rpm {
            if !b.take(1.0, now) {
                return false;
            }
        }
        if let Some(b) = &mut self.tpm {
            if !b.take(est_tokens, now) {
                return false;
            }
        }
        true
    }

    fn rate_adjust_tpm(&mut self, delta: f64, now: Instant) {
        if let Some(b) = &mut self.tpm {
            b.adjust(delta, now);
        }
    }
}

/// 三层额度调度层级：月 → 周 → 5 小时。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TierLevel {
    Monthly = 0,
    Weekly = 1,
    FiveHour = 2,
}

impl TierLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            TierLevel::Monthly => "M",
            TierLevel::Weekly => "W",
            TierLevel::FiveHour => "H",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TierLevel::Monthly => "月度",
            TierLevel::Weekly => "周度",
            TierLevel::FiveHour => "5小时",
        }
    }

    pub fn next(self) -> Option<Self> {
        match self {
            TierLevel::Monthly => Some(TierLevel::Weekly),
            TierLevel::Weekly => Some(TierLevel::FiveHour),
            TierLevel::FiveHour => None,
        }
    }

    pub fn from_str_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "M" | "MONTH" | "MONTHLY" => Some(TierLevel::Monthly),
            "W" | "WEEK" | "WEEKLY" => Some(TierLevel::Weekly),
            "H" | "5H" | "FIVEHOUR" | "FIVE_HOUR" | "ROLLING" => Some(TierLevel::FiveHour),
            _ => None,
        }
    }
}

/// 上游错误分类：额度窗口耗尽与瞬时限流必须区分处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    AuthInvalid,
    BillingInsufficient,
    QuotaExhausted,
    RateLimited,
    ServerError,
    Other,
}

#[derive(Debug, Clone)]
pub struct ErrorReport {
    pub reason: String,
    pub kind: ErrorKind,
    pub window: Option<TierLevel>,
}

pub const TIER_BAND_TOLERANCE: f64 = 0.06;

#[derive(Debug, Clone)]
pub struct Lease {
    pub account: String,
    pub provider: String,
    pub target: RouteTarget,
    pub reserved_tokens: f64,
    pub started_at: f64,
    /// 调度决策说明（策略 / 选区 / 是否实时额度 / 亲和 / 重排）
    pub decision: String,
    /// tiered 策略下本次命中的额度层（亲和路径可能为 None）
    pub tier: Option<TierLevel>,
}

pub struct AcquireSpec<'a> {
    pub route: &'a Route,
    pub affinity_key: &'a str,
    pub exclude_accounts: &'a HashSet<String>,
    pub exclude_providers: &'a HashSet<String>,
    pub ignore_binding: bool,
    pub est_tokens: f64,
    /// 请求级覆盖：只允许该账号
    pub force_account: Option<&'a str>,
    /// 请求级覆盖：只允许该供应商
    pub force_provider: Option<&'a str>,
    /// tiered 策略的起始层（默认从月度层开始）
    pub start_tier: Option<TierLevel>,
    /// 聚合作用域允许的账号；None 表示不按账号过滤。
    pub allowed_accounts: Option<&'a HashSet<String>>,
}

struct CandidateInfo {
    name: String,
    priority: i32,
    metered: bool,
    zone: String,
    deficit: f64,
    remaining_ratio: f64,
    live: bool,
    load_ratio: f64,
    last_used: f64,
    healthy: bool,
    has_cap: bool,
    rate_ok: bool,
    /// 三个额度窗口的折算分：[M(%/天), W(%/天), H(%/小时)]；None=无实时窗口或重置时间不可用
    tier_scores: [Option<f64>; 3],
}

enum TryResult {
    Got(Lease),
    Wait(Duration),
    None,
}

pub struct Pool {
    cfg: Arc<Config>,
    store: Arc<Store>,
    inner: Mutex<PoolInner>,
}

#[derive(Debug, Clone)]
struct LiveQuotaEntry {
    fetched_at: i64,
    windows: Vec<LiveWindow>,
}

struct PoolInner {
    accounts: IndexMap<String, AccountRuntime>,
    /// 实时套餐额度缓存（由 /api/quota 与调度前按需探测更新）
    live: HashMap<String, LiveQuotaEntry>,
    live_attempt_at: HashMap<String, i64>,
    live_probing: HashSet<String>,
    /// 连续探测失败次数（用于指数退避）
    live_failures: HashMap<String, u32>,
    /// 全局探测预算窗口起点 / 已用次数（每分钟 probes_per_minute）
    probe_window_start: i64,
    probe_window_count: u32,
}

/// 由实时窗口折算出的调度状态。
#[derive(Debug, Clone)]
struct LiveState {
    zone: String,
    deficit: f64,
    remaining_ratio: f64,
}

impl Pool {
    pub fn new(cfg: Arc<Config>, store: Arc<Store>) -> Self {
        let mut accounts = IndexMap::new();
        for provider in cfg.providers.values() {
            for acc in &provider.accounts {
                accounts.insert(
                    acc.name.clone(),
                    AccountRuntime::new(provider, acc.clone()),
                );
            }
        }
        let pool = Self {
            cfg: Arc::clone(&cfg),
            store: Arc::clone(&store),
            inner: Mutex::new(PoolInner {
                accounts,
                live: HashMap::new(),
                live_attempt_at: HashMap::new(),
                live_probing: HashSet::new(),
                live_failures: HashMap::new(),
                probe_window_start: 0,
                probe_window_count: 0,
            }),
        };
        pool.restore_states();
        pool
    }

    fn restore_states(&self) {
        let saved: Vec<AccountStateRow> = self.store.load_account_states();
        let now = now_f64();
        let mut inner = self.inner.lock().unwrap();
        for row in saved {
            let Some(rt) = inner.accounts.get_mut(&row.name) else {
                continue;
            };
            if rt.disabled && !row.disabled {
                // 未配密钥保持禁用
                continue;
            }
            if row.disabled {
                rt.disabled = true;
                if !row.disabled_reason.is_empty() {
                    rt.disabled_reason = row.disabled_reason;
                }
            }
            if row.cooldown_until > now {
                rt.cooldown_until = row.cooldown_until;
                rt.cooldown_reason = row.cooldown_reason;
                rt.last_error = row.last_error;
                rt.failures = row.failures;
            }
        }
    }

    fn persist(&self, rt: &AccountRuntime) {
        self.store.save_account_state(&AccountStateRow {
            name: rt.name.clone(),
            disabled: rt.disabled,
            disabled_reason: rt.disabled_reason.clone(),
            cooldown_until: rt.cooldown_until,
            cooldown_reason: rt.cooldown_reason.clone(),
            last_error: rt.last_error.clone(),
            failures: rt.failures,
        });
    }

    pub fn cfg(&self) -> &Config {
        &self.cfg
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// 已启用账号集合；临时冷却和额度不代表配置失效。
    pub fn enabled_account_names(&self) -> HashSet<String> {
        let inner = self.inner.lock().unwrap();
        inner
            .accounts
            .iter()
            .filter(|(_, rt)| !rt.disabled)
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// 账号是否启用且不在冷却中（实时额度探测前过滤）。
    pub fn account_active(&self, name: &str) -> bool {
        let now = now_f64();
        let inner = self.inner.lock().unwrap();
        inner
            .accounts
            .get(name)
            .map(|rt| !rt.disabled && rt.cooldown_until <= now)
            .unwrap_or(false)
    }

    pub fn live_quota(&self, name: &str) -> Option<Vec<LiveWindow>> {
        let inner = self.inner.lock().unwrap();
        inner.live.get(name).map(|e| e.windows.clone())
    }

    pub fn live_fetched_at(&self, name: &str) -> Option<i64> {
        let inner = self.inner.lock().unwrap();
        inner.live.get(name).map(|e| e.fetched_at)
    }

    pub fn live_probe_failures(&self, name: &str) -> u32 {
        let inner = self.inner.lock().unwrap();
        inner.live_failures.get(name).copied().unwrap_or(0)
    }

    pub fn set_live_quota(&self, account: &str, windows: Vec<LiveWindow>, now: i64) {
        let mut inner = self.inner.lock().unwrap();
        inner.live.insert(
            account.to_string(),
            LiveQuotaEntry {
                fetched_at: now,
                windows,
            },
        );
        inner.live_attempt_at.insert(account.to_string(), now);
        inner.live_probing.remove(account);
        inner.live_failures.remove(account);
    }

    pub fn note_live_attempt(&self, account: &str, now: i64) {
        let mut inner = self.inner.lock().unwrap();
        inner.live_attempt_at.insert(account.to_string(), now);
    }

    /// 计算账号当前的自适应 TTL：正常 300s；接近额度阈值/临近重置时 60s。
    pub fn live_ttl_seconds(&self, account: &str, now: i64, cfg: &crate::config::QuotaLiveConfig) -> i64 {
        let inner = self.inner.lock().unwrap();
        let Some(entry) = inner.live.get(account) else {
            return 0;
        };
        let policy = &self.cfg.pool.quota;
        let q = inner
            .accounts
            .get(account)
            .and_then(|rt| rt.account.quota.as_ref());
        let hard = q
            .and_then(|q| q.hard_floor)
            .unwrap_or(policy.hard_floor);
        let urgent = entry.windows.iter().any(|w| {
            let used = (w.percent / 100.0).clamp(0.0, 1.0);
            let near_threshold = used >= (1.0 - hard).clamp(0.0, 1.0);
            let near_reset = w
                .reset_at
                .map(|r| r > now && r - now <= cfg.urgent_reset_seconds)
                .unwrap_or(false);
            let bad = w.status.to_ascii_lowercase();
            let status_bad = bad.contains("limit") || bad.contains("exhaust") || bad.contains("blocked");
            near_threshold || near_reset || status_bad
        });
        let ttl = if urgent {
            cfg.urgent_ttl_seconds
        } else {
            cfg.base_ttl_seconds
        };
        ttl.max(1)
    }

    /// 缓存是否过期（用于调度前按需后台刷新）。
    pub fn live_is_stale(&self, account: &str, now: i64, cfg: &crate::config::QuotaLiveConfig) -> bool {
        let (fetched_at, stale_by_reset) = {
            let inner = self.inner.lock().unwrap();
            match inner.live.get(account) {
                Some(entry) => (
                    entry.fetched_at,
                    entry
                        .windows
                        .iter()
                        .any(|w| w.reset_at.map(|r| r <= now && entry.fetched_at < r).unwrap_or(false)),
                ),
                None => return true,
            }
        };
        let ttl = self.live_ttl_seconds(account, now, cfg);
        now.saturating_sub(fetched_at) >= ttl || stale_by_reset
    }

    /// 兼容旧调用：按固定 ttl/retry 判断是否允许探测。
    pub fn begin_live_probe(&self, account: &str, now: i64, ttl: i64, retry: i64) -> bool {
        self.begin_live_probe_ex(account, now, ttl, retry, 0, false, &crate::config::QuotaLiveConfig::default())
    }

    /// 尝试占用一次探测名额：单飞 + TTL/最小间隔 + 失败指数退避 + 全局每分钟预算。
    pub fn begin_live_probe_ex(
        &self,
        account: &str,
        now: i64,
        ttl: i64,
        base_retry: i64,
        failures: u32,
        force: bool,
        probe_cfg: &crate::config::QuotaLiveConfig,
    ) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if inner.live_probing.contains(account) {
            return false;
        }
        // 全局每分钟探测预算
        let max_per_min = probe_cfg.probes_per_minute.max(1) as u32;
        if now.saturating_sub(inner.probe_window_start) >= 60 || inner.probe_window_start == 0 {
            inner.probe_window_start = now;
            inner.probe_window_count = 0;
        }
        if inner.probe_window_count >= max_per_min {
            return false;
        }
        // 失败退避：base * 2^(failures-1) capped
        if failures > 0 {
            let backoff = base_retry
                .saturating_mul(1i64 << failures.min(8).saturating_sub(1) as u32)
                .min(probe_cfg.failure_backoff_max_seconds.max(base_retry))
                .max(1);
            if let Some(at) = inner.live_attempt_at.get(account) {
                if now.saturating_sub(*at) < backoff {
                    return false;
                }
            }
        }
        let min_gap = if force {
            0
        } else {
            probe_cfg.min_probe_interval_seconds.max(1)
        };
        if let Some(at) = inner.live_attempt_at.get(account) {
            if now.saturating_sub(*at) < min_gap {
                return false;
            }
        }
        if !force {
            if let Some(e) = inner.live.get(account) {
                if now.saturating_sub(e.fetched_at) < ttl.max(1) {
                    return false;
                }
            }
        }
        inner.live_probing.insert(account.to_string());
        inner.live_attempt_at.insert(account.to_string(), now);
        inner.probe_window_count = inner.probe_window_count.saturating_add(1);
        true
    }

    pub fn finish_live_probe(&self, account: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.live_probing.remove(account);
        let f = inner.live_failures.entry(account.to_string()).or_insert(0);
        *f = f.saturating_add(1);
    }

    pub fn finish_live_probe_success(&self, account: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.live_probing.remove(account);
        inner.live_failures.remove(account);
    }

    /// 兼容测试/外部查询：账号在指定路由下的候选顺序（按路由目标顺序）。
    pub fn candidate_names(&self, route: &Route) -> Vec<String> {
        self.candidate_names_filtered(route, None)
    }

    pub fn candidate_names_filtered(
        &self,
        route: &Route,
        allowed_accounts: Option<&HashSet<String>>,
    ) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for t in &route.targets {
            if let Some(p) = self.cfg.providers.get(&t.provider) {
                for a in &p.accounts {
                    if allowed_accounts
                        .map(|set| set.contains(&a.name))
                        .unwrap_or(true)
                        && seen.insert(a.name.clone())
                    {
                        out.push(a.name.clone());
                    }
                }
            }
        }
        out
    }

    pub fn affinity_key(&self, headers: &HashMap<String, String>, body: &Value) -> String {
        for rule in &self.cfg.affinity.by {
            let value = if let Some(path) = rule.strip_prefix("body:") {
                dig(body, path)
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        _ => String::new(),
                    })
                    .unwrap_or_default()
            } else {
                headers.get(rule).cloned().unwrap_or_default()
            };
            let value = value.trim();
            if !value.is_empty() {
                return value.chars().take(200).collect();
            }
        }
        String::new()
    }

    pub fn is_compaction(&self, headers: &HashMap<String, String>, body: &Value) -> bool {
        let c = &self.cfg.affinity.compact;
        if !c.enabled {
            return false;
        }
        for h in &c.headers {
            if headers
                .get(h)
                .map(|v| truthy(v))
                .unwrap_or(false)
            {
                return true;
            }
        }
        for path in &c.body_paths {
            if let Some(v) = dig(body, path) {
                match v {
                    Value::Bool(true) => return true,
                    Value::String(s) if truthy(s) => return true,
                    _ => {}
                }
            }
        }
        let blob = compact_blob(body).to_lowercase();
        c.prompts.iter().any(|p| {
            let p = p.trim().to_lowercase();
            !p.is_empty() && blob.contains(&p)
        })
    }

    pub fn quota_snapshot(&self, account: &str) -> Option<QuotaSnapshot> {
        let inner = self.inner.lock().unwrap();
        let rt = inner.accounts.get(account)?;
        let q = rt.account.quota.as_ref()?;
        Some(compute_quota_snapshot(
            &self.cfg,
            &self.store,
            account,
            q,
            now_ts(),
        ))
    }

    async fn acquire_impl(&self, spec: AcquireSpec<'_>) -> Option<Lease> {
        let deadline = Instant::now()
            + Duration::from_secs_f64(self.cfg.pool.queue_timeout_seconds.max(0.0));
        let sticky_until = Instant::now()
            + Duration::from_secs_f64(self.cfg.pool.sticky_wait_seconds.max(0.0));
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            match self.try_acquire(&spec, sticky_until, now) {
                TryResult::Got(lease) => return Some(lease),
                TryResult::None => return None,
                TryResult::Wait(d) => {
                    let remain = deadline.saturating_duration_since(now);
                    if remain.is_zero() {
                        return None;
                    }
                    let sleep_for = d.min(remain).max(Duration::from_millis(5));
                    tokio::time::sleep(sleep_for).await;
                }
            }
        }
    }

    pub async fn acquire(&self, spec: AcquireSpec<'_>) -> Option<Lease> {
        self.acquire_impl(spec).await
    }

    fn try_acquire(&self, spec: &AcquireSpec<'_>, sticky_until: Instant, now: Instant) -> TryResult {
        let mut inner = self.inner.lock().unwrap();
        let now_wall = now_f64();
        let strategy = self.cfg.pool.strategy.as_str();
        let explicit = self
            .cfg
            .affinity
            .map
            .get(spec.affinity_key)
            .cloned()
            .unwrap_or_default();
        let forced = spec.force_account.is_some() || spec.force_provider.is_some();
        let mut bound_name = if spec.ignore_binding || forced {
            if !forced && self.cfg.affinity.compact.respect_map {
                explicit
            } else {
                String::new()
            }
        } else if !explicit.is_empty() {
            explicit
        } else if spec.affinity_key.is_empty() {
            String::new()
        } else {
            self.store
                .get_binding(spec.affinity_key, self.cfg.affinity.ttl_seconds)
                .map(|b| b.account)
                .unwrap_or_default()
        };

        // 路由展开（保持目标顺序、账号去重）
        let mut route_candidates: Vec<(String, RouteTarget)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for target in &spec.route.targets {
            if spec.exclude_providers.contains(&target.provider) {
                continue;
            }
            if let Some(fp) = spec.force_provider {
                if target.provider != fp {
                    continue;
                }
            }
            let Some(provider) = self.cfg.providers.get(&target.provider) else {
                continue;
            };
            for acc in &provider.accounts {
                if spec.exclude_accounts.contains(&acc.name) {
                    continue;
                }
                if spec
                    .allowed_accounts
                    .map(|set| !set.contains(&acc.name))
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(fa) = spec.force_account {
                    if acc.name != fa {
                        continue;
                    }
                }
                if seen.insert(acc.name.clone()) {
                    route_candidates.push((acc.name.clone(), target.clone()));
                }
            }
        }
        if route_candidates.is_empty() {
            return TryResult::None;
        }

        let policy = &self.cfg.pool.quota;
        let mut infos: Vec<CandidateInfo> = Vec::new();
        for (name, target) in &route_candidates {
            let Some(rt) = inner.accounts.get(name) else {
                continue;
            };
            let healthy = rt.healthy(now_wall);
            let has_cap = rt.active < rt.max_concurrency;
            let rate_ok = rt.rate_can_take(spec.est_tokens, now);
            let entry_windows = inner.live.get(name).map(|entry| entry.windows.clone());
            let tier_scores = entry_windows
                .as_deref()
                .map(|ws| live_tier_scores(ws, now_wall))
                .unwrap_or([None, None, None]);
            let live = entry_windows.as_deref().and_then(|ws| {
                live_state(
                    ws,
                    policy,
                    rt.account.quota.as_ref(),
                    now_wall,
                )
            });
            let (metered, zone, deficit, remaining_ratio, live_flag) = match live {
                Some(state) => (
                    true,
                    state.zone,
                    state.deficit,
                    state.remaining_ratio,
                    true,
                ),
                None => match rt.account.quota.as_ref() {
                    Some(q) => {
                        let snap = compute_quota_snapshot(&self.cfg, &self.store, name, q, now_ts());
                        (true, snap.zone, snap.deficit, snap.remaining_ratio, false)
                    }
                    None => (false, "free".to_string(), 0.0, 1.0, false),
                },
            };
            let capacity = (rt.max_concurrency.max(1) as f64)
                * rt.weight.max(0.01)
                * target.weight.max(0.01);
            let load_ratio = (rt.active as f64) / capacity.max(1e-6);
            infos.push(CandidateInfo {
                name: name.clone(),
                priority: target.priority,
                metered,
                zone,
                deficit,
                remaining_ratio,
                live: live_flag,
                load_ratio,
                last_used: rt.last_used,
                healthy,
                has_cap,
                rate_ok,
                tier_scores,
            });
        }

        // 亲和账号不存在/被排除时清空绑定（不等待）
        let bound_idx = if bound_name.is_empty() {
            None
        } else {
            let idx = infos.iter().position(|c| c.name == bound_name);
            if idx.is_none() {
                bound_name.clear();
            }
            idx
        };

        // 并发槽位是软上限：优先选择未达上限的账号；当路由候选全部达到软上限时，
        // 允许在软上限之上继续加并发（仍受健康/额度/限速桶约束），不因全忙直接排队。
        let any_free = infos
            .iter()
            .any(|c| c.healthy && c.zone != "hard" && c.has_cap && c.rate_ok);

        // 1) 绑定账号可用且非 hard：直接回原账号吃缓存
        if let Some(idx) = bound_idx {
            let c = &infos[idx];
            if c.healthy && c.zone != "hard" {
                if c.rate_ok && (c.has_cap || !any_free) {
                    let overflow = !c.has_cap;
                    let aff_tier = if strategy == "tiered" {
                        let mut t = Some(spec.start_tier.unwrap_or(TierLevel::Monthly));
                        let mut found = None;
                        while let Some(lvl) = t {
                            if c.tier_scores[lvl as usize].is_some() {
                                found = Some(lvl);
                                break;
                            }
                            t = lvl.next();
                        }
                        found
                    } else {
                        None
                    };
                    let decision = format!(
                        "strategy=affinity;account={};zone={};live={};metered={};affinity=true;rebalance={}{}{}",
                        c.name,
                        c.zone,
                        c.live,
                        c.metered,
                        spec.ignore_binding,
                        aff_tier
                            .map(|t| format!(";tier={}", t.as_str()))
                            .unwrap_or_default(),
                        if overflow { ";soft_cap=overflow" } else { "" }
                    );
                    return self.take_candidate(
                        &mut inner,
                        &route_candidates,
                        &c.name,
                        spec.est_tokens,
                        now,
                        now_wall,
                        &decision,
                        aff_tier,
                        overflow,
                    );
                }
                // 健康但正忙/限速桶暂空：短暂等它，保住缓存
                if Instant::now() < sticky_until {
                    let remain = sticky_until.saturating_duration_since(Instant::now());
                    return TryResult::Wait(remain.min(Duration::from_millis(100)));
                }
            }
        }
        // sticky deadline 已过：不再等待绑定
        let _ = &mut bound_name;

        // 2) 过滤不可用
        let mut usable: Vec<&CandidateInfo> = infos
            .iter()
            .filter(|c| c.healthy && c.zone != "hard")
            .collect();
        // emergency：没有任何非 hard 候选时，才允许 hard 账户兜底
        if usable.is_empty() && policy.below_floor == BelowFloor::Emergency {
            usable = infos.iter().filter(|c| c.healthy).collect();
        }
        if usable.is_empty() {
            return TryResult::None;
        }

        // 3) 有 normal 且有容量/速率预算时只选 normal；否则允许其余非 hard 账号
        let has_normal_free = usable
            .iter()
            .any(|c| c.zone == "normal" && c.has_cap && c.rate_ok);
        let mut eligible: Vec<&CandidateInfo> = usable
            .into_iter()
            .filter(|c| {
                if has_normal_free {
                    c.zone == "normal"
                } else {
                    c.zone != "hard"
                }
            })
            .collect();

        // 4) 免费通道优先（配置 free_first 时）
        if policy.free_first {
            let free: Vec<&CandidateInfo> = eligible
                .iter()
                .copied()
                .filter(|c| !c.metered)
                .collect();
            if free.iter().any(|c| c.has_cap && c.rate_ok) {
                eligible = free;
            }
        }

        // 并发槽位软上限：先选有空闲槽位的候选；全部满槽时放行超发（overflow），
        // 仍要求速率桶可用，由上游真实并发/限速信号兜底。
        let free_with_cap: Vec<&CandidateInfo> = eligible
            .iter()
            .copied()
            .filter(|c| c.has_cap && c.rate_ok)
            .collect();
        let (free_now, overflow) = if !free_with_cap.is_empty() {
            (free_with_cap, false)
        } else {
            let overflow_now: Vec<&CandidateInfo> = eligible
                .iter()
                .copied()
                .filter(|c| c.rate_ok)
                .collect();
            if overflow_now.is_empty() {
                return TryResult::Wait(Duration::from_millis(50));
            }
            (overflow_now, true)
        };

        // 5) 选择
        let respect_priority = strategy == "progress" || strategy == "quota" || strategy == "priority" || strategy == "tiered";
        let min_priority = if respect_priority {
            free_now.iter().map(|c| c.priority).min().unwrap_or(1)
        } else {
            i32::MIN
        };
        let tier: Vec<&CandidateInfo> = free_now
            .into_iter()
            .filter(|c| !respect_priority || c.priority == min_priority)
            .collect();
        let mut chosen_tier: Option<TierLevel> = None;
        let mut score_label: Option<(f64, f64)> = None;
        let chosen: Option<&CandidateInfo> = if strategy == "tiered" {
            let start = spec.start_tier.unwrap_or(TierLevel::Monthly);
            let mut picked: Option<&CandidateInfo> = None;
            let mut lvl = Some(start);
            while let Some(level) = lvl {
                let scored: Vec<(&CandidateInfo, f64)> = tier
                    .iter()
                    .filter_map(|c| c.tier_scores[level as usize].map(|s| (*c, s)))
                    .filter(|(_, s)| s.is_finite() && *s > 0.0)
                    .collect();
                if !scored.is_empty() {
                    let max = scored
                        .iter()
                        .map(|(_, s)| *s)
                        .fold(f64::NEG_INFINITY, f64::max);
                    if max > 0.0 {
                        let threshold = max * (1.0 - TIER_BAND_TOLERANCE);
                        let band: Vec<&CandidateInfo> = scored
                            .iter()
                            .filter(|(_, s)| *s >= threshold - 1e-9)
                            .map(|(c, _)| *c)
                            .collect();
                        let band_pick = band.iter().copied().min_by(|a, b| {
                            a.load_ratio
                                .partial_cmp(&b.load_ratio)
                                .unwrap_or(std::cmp::Ordering::Equal)
                                .then(
                                    a.last_used
                                        .partial_cmp(&b.last_used)
                                        .unwrap_or(std::cmp::Ordering::Equal),
                                )
                        });
                        if let Some(c) = band_pick {
                            let sc = c.tier_scores[level as usize].unwrap_or(0.0);
                            chosen_tier = Some(level);
                            score_label = Some((sc, max));
                            picked = Some(c);
                            break;
                        }
                    }
                }
                lvl = level.next();
            }
            // 无任何实时百分比窗口的账号走兜底（不拿本地 token 估算参与三层评分）
            if picked.is_none() {
                let fallback: Vec<&CandidateInfo> = tier
                    .iter()
                    .copied()
                    .filter(|c| c.tier_scores.iter().all(|s| s.is_none()))
                    .collect();
                picked = fallback.iter().copied().min_by(|a, b| {
                    a.load_ratio
                        .partial_cmp(&b.load_ratio)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(
                            a.last_used
                                .partial_cmp(&b.last_used)
                                .unwrap_or(std::cmp::Ordering::Equal),
                        )
                });
            }
            picked
        } else {
            match strategy {
                "round_robin" => tier
                    .iter()
                    .copied()
                    .min_by(|a, b| a.last_used.partial_cmp(&b.last_used).unwrap_or(std::cmp::Ordering::Equal)),
                "least_busy" | "priority" => tier.iter().copied().min_by(|a, b| {
                    a.load_ratio
                        .partial_cmp(&b.load_ratio)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(
                            a.last_used
                                .partial_cmp(&b.last_used)
                                .unwrap_or(std::cmp::Ordering::Equal),
                        )
                }),
                "quota" => tier.iter().copied().min_by(|a, b| {
                    // 剩余额度比例最高优先；同剩余比负载，再比最近使用
                    b.remaining_ratio
                        .partial_cmp(&a.remaining_ratio)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(
                            a.load_ratio
                                .partial_cmp(&b.load_ratio)
                                .unwrap_or(std::cmp::Ordering::Equal),
                        )
                        .then(
                            a.last_used
                                .partial_cmp(&b.last_used)
                                .unwrap_or(std::cmp::Ordering::Equal),
                        )
                }),
                _ => tier.iter().copied().min_by(|a, b| {
                    // 进度同步：落后时间进度更多（deficit 更大）优先；同进度比负载
                    b.deficit
                        .partial_cmp(&a.deficit)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(
                            a.load_ratio
                                .partial_cmp(&b.load_ratio)
                                .unwrap_or(std::cmp::Ordering::Equal),
                        )
                        .then(
                            a.last_used
                                .partial_cmp(&b.last_used)
                                .unwrap_or(std::cmp::Ordering::Equal),
                        )
                }),
            }
        };
        let Some(chosen) = chosen else {
            return TryResult::Wait(Duration::from_millis(50));
        };
        let name = chosen.name.clone();
        let mut decision = format!(
            "strategy={};account={};zone={};live={};metered={};affinity={};rebalance={}",
            strategy,
            chosen.name,
            chosen.zone,
            chosen.live,
            chosen.metered,
            bound_idx
                .map(|i| infos.get(i).map(|c| c.name == chosen.name).unwrap_or(false))
                .unwrap_or(false),
            spec.ignore_binding
        );
        if let Some(t) = chosen_tier {
            decision.push_str(&format!(";tier={}", t.as_str()));
        }
        if let Some((sc, max)) = score_label {
            decision.push_str(&format!(";score={:.4};max={:.4}", sc, max));
        }
        if overflow {
            decision.push_str(";soft_cap=overflow");
        }
        self.take_candidate(
            &mut inner,
            &route_candidates,
            &name,
            spec.est_tokens,
            now,
            now_wall,
            &decision,
            chosen_tier,
            overflow,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn take_candidate(
        &self,
        inner: &mut PoolInner,
        route_candidates: &[(String, RouteTarget)],
        name: &str,
        est_tokens: f64,
        now: Instant,
        now_wall: f64,
        decision: &str,
        tier: Option<TierLevel>,
        overflow: bool,
    ) -> TryResult {
        let Some((_, target)) = route_candidates.iter().find(|(n, _)| n == name) else {
            return TryResult::Wait(Duration::from_millis(50));
        };
        let Some(rt) = inner.accounts.get_mut(name) else {
            return TryResult::Wait(Duration::from_millis(50));
        };
        // 并发槽位是软上限：正常优先空闲槽位，路由全部满槽时允许 overflow 超发。
        if (!overflow && rt.active >= rt.max_concurrency) || !rt.rate_take(est_tokens, now) {
            return TryResult::Wait(Duration::from_millis(50));
        }
        rt.active += 1;
        rt.last_used = now_wall;
        TryResult::Got(Lease {
            account: rt.name.clone(),
            provider: rt.provider.clone(),
            target: target.clone(),
            reserved_tokens: est_tokens,
            started_at: now_wall,
            decision: decision.to_string(),
            tier,
        })
    }

    pub fn release(&self, lease: &Lease, actual_tokens: Option<f64>) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(rt) = inner.accounts.get_mut(&lease.account) {
            rt.active = rt.active.saturating_sub(1);
            rt.served += 1;
            if let Some(actual) = actual_tokens {
                let delta = lease.reserved_tokens - actual;
                rt.rate_adjust_tpm(delta, Instant::now());
            }
        }
    }

    pub fn report_success(&self, account: &str) {
        let mut inner = self.inner.lock().unwrap();
        let Some(rt) = inner.accounts.get_mut(account) else {
            return;
        };
        let changed = rt.cooldown_until != 0.0 || rt.failures != 0 || !rt.last_error.is_empty();
        rt.cooldown_until = 0.0;
        rt.cooldown_reason.clear();
        rt.last_error.clear();
        rt.failures = 0;
        drop(inner);
        if changed {
            if let Some(rt) = self.inner.lock().unwrap().accounts.get(account) {
                self.persist(rt);
            }
        }
    }

    /// 根据上游状态更新账号状态并返回日志原因。
    pub fn report_error(
        &self,
        account: &str,
        status: u16,
        retry_after: Option<f64>,
        body_text: &str,
    ) -> String {
        self.report_error_detailed(account, status, retry_after, body_text)
            .reason
    }

    /// 多信号错误分类：HTTP 状态 + 结构化错误码/正文 + 响应头(retry_after) + 实时额度窗口。
    pub fn report_error_detailed(
        &self,
        account: &str,
        status: u16,
        retry_after: Option<f64>,
        body_text: &str,
    ) -> ErrorReport {
        let now = now_f64();
        let now_i = now_ts();
        let snippet: String = body_text
            .trim()
            .replace('\n', " ")
            .chars()
            .take(300)
            .collect();
        let lower_full = body_text.to_lowercase();
        let tokens = error_tokens(body_text);
        let cfg = &self.cfg;
        let live_windows = {
            let inner = self.inner.lock().unwrap();
            inner
                .live
                .get(account)
                .map(|e| e.windows.clone())
                .unwrap_or_default()
        };
        let mut inner = self.inner.lock().unwrap();
        let Some(rt) = inner.accounts.get_mut(account) else {
            return ErrorReport {
                reason: format!("未知账号 {account}"),
                kind: ErrorKind::Other,
                window: None,
            };
        };
        rt.failures += 1;
        rt.last_error = if snippet.is_empty() {
            status.to_string()
        } else {
            format!("{status}: {snippet}")
        };

        let disable = cfg.pool.disable_status.contains(&(status as u16));
        if disable {
            rt.disabled = true;
            rt.disabled_reason = format!(
                "HTTP {status}：密钥可能失效，已摘除，请检查后在面板恢复"
            );
            let reason = rt.disabled_reason.clone();
            self.persist(rt);
            return ErrorReport {
                reason,
                kind: ErrorKind::AuthInvalid,
                window: None,
            };
        }
        if lower_full.contains("browser_signature_banned") || lower_full.contains("error_1010") {
            let reason = "上游 Cloudflare 按客户端签名拦截（检查 User-Agent），账号未摘除".to_string();
            rt.last_error = reason.clone();
            return ErrorReport {
                reason,
                kind: ErrorKind::Other,
                window: None,
            };
        }

        let billing_strong = status == 402
            || tokens.contains("insufficient balance")
            || tokens.contains("insufficient_quota")
            || tokens.contains("insufficient funds")
            || tokens.contains("payment required")
            || tokens.contains("credit balance")
            || tokens.contains("余额不足")
            || tokens.contains("余额不够");
        let transient_strong = tokens.contains("rate_limit_exceeded")
            || tokens.contains("rate limit reached")
            || tokens.contains("rate limit exceeded")
            || tokens.contains("too many requests")
            || tokens.contains("tokens per minute")
            || tokens.contains("requests per minute")
            || tokens.contains("per minute")
            || tokens.contains("rpm limit")
            || tokens.contains("tpm limit")
            || tokens.contains("concurrency limit")
            || tokens.contains("try again later");
        let quota_explicit = tokens.contains("gousagelimiterror")
            || tokens.contains("resets in")
            || tokens.contains("resets after")
            || tokens.contains("usage_limit_exceeded")
            || tokens.contains("quota_exhausted")
            || tokens.contains("exceeded your current quota")
            || tokens.contains("quota exceeded")
            || tokens.contains("monthly limit")
            || tokens.contains("weekly limit")
            || tokens.contains("5-hour limit")
            || tokens.contains("5 hour limit")
            || tokens.contains("额度用完")
            || tokens.contains("额度耗尽");
        let quota_generic = tokens.contains("usage limit");
        let exhausted_window = classify_exhausted_window(&live_windows, body_text, now_i);

        if billing_strong {
            let wait = quota_wait(body_text, cfg.pool.quota_cooldown_seconds);
            rt.cooldown_until = now + wait;
            rt.cooldown_reason = "余额/账单额度不足".into();
            let reason = format!("余额/额度不足（上游提示 {} 后恢复）", human_duration(wait));
            self.persist(rt);
            return ErrorReport {
                reason,
                kind: ErrorKind::BillingInsufficient,
                window: None,
            };
        }

        // 强额度信号或 429 + 实时窗口明确耗尽：判为额度窗口耗尽。
        // 注意 GoUsageLimitError 正文里可能同时带 type=rate_limit_error，必须先判强额度信号。
        let quota_like = quota_explicit
            || (quota_generic && !transient_strong)
            || (status == 429 && exhausted_window.is_some());
        if quota_like {
            let window = exhausted_window.or_else(|| {
                // 从 resets in 时长反推层级（仅作兜底，不替代实时窗口）
                parse_reset_waits(body_text).and_then(|s| {
                    if s <= 6.0 * 3600.0 {
                        Some(TierLevel::FiveHour)
                    } else {
                        None
                    }
                })
            });
            let mut wait = quota_wait(body_text, cfg.pool.quota_cooldown_seconds);
            if let Some((lvl, reset_at)) = preferred_window_reset(&live_windows, window, now_i) {
                let by_reset = (reset_at - now_i).max(1) as f64 + 60.0;
                if by_reset.min(86400.0) > wait || parse_reset_waits(body_text).is_none() {
                    wait = by_reset.min(86400.0);
                }
                let wname = lvl.label();
                rt.cooldown_until = now + wait;
                rt.cooldown_reason = format!("{wname}额度耗尽");
                let reason = format!(
                    "额度耗尽（{}，上游提示 {} 后恢复）",
                    wname,
                    human_duration(wait)
                );
                self.persist(rt);
                return ErrorReport {
                    reason,
                    kind: ErrorKind::QuotaExhausted,
                    window: Some(lvl),
                };
            }
            rt.cooldown_until = now + wait;
            rt.cooldown_reason = "额度耗尽".into();
            let reason = format!("额度耗尽（上游提示 {} 后恢复）", human_duration(wait));
            self.persist(rt);
            return ErrorReport {
                reason,
                kind: ErrorKind::QuotaExhausted,
                window,
            };
        }

        // 瞬时限流：429 或明确速率/并发信号；仅短冷却、不标记额度窗口耗尽。
        if status == 429 || transient_strong {
            let mut wait = cfg.pool.cooldown_seconds;
            if cfg.pool.respect_retry_after {
                if let Some(ra) = retry_after {
                    if ra.is_finite() && ra > 0.0 {
                        wait = ra.clamp(1.0, cfg.pool.retry_after_cap);
                    }
                }
            }
            rt.cooldown_until = now + wait;
            rt.cooldown_reason = "瞬时限流".into();
            let reason = format!("瞬时限流，冷却 {}s", wait as i64);
            self.persist(rt);
            return ErrorReport {
                reason,
                kind: ErrorKind::RateLimited,
                window: None,
            };
        }
        if status >= 500 {
            let wait = 60.0_f64.min(cfg.pool.cooldown_seconds);
            rt.cooldown_until = now + wait;
            rt.cooldown_reason = format!("上游 {status}");
            let reason = format!("上游 {status}，冷却 {}s", wait as i64);
            self.persist(rt);
            return ErrorReport {
                reason,
                kind: ErrorKind::ServerError,
                window: None,
            };
        }
        ErrorReport {
            reason: rt.last_error.clone(),
            kind: ErrorKind::Other,
            window: None,
        }
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(rt) = inner.accounts.get_mut(name) else {
            return false;
        };
        if enabled {
            rt.disabled = false;
            rt.disabled_reason.clear();
            rt.cooldown_until = 0.0;
            rt.cooldown_reason.clear();
            rt.failures = 0;
        } else {
            rt.disabled = true;
            rt.disabled_reason = "手动停用".into();
        }
        let snapshot = rt.clone_for_persist();
        drop(inner);
        self.store.save_account_state(&snapshot);
        true
    }

    pub fn clear_cooldown(&self, name: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(rt) = inner.accounts.get_mut(name) else {
            return false;
        };
        rt.cooldown_until = 0.0;
        rt.cooldown_reason.clear();
        rt.failures = 0;
        let snapshot = rt.clone_for_persist();
        drop(inner);
        self.store.save_account_state(&snapshot);
        true
    }

    pub fn quota_snapshots(&self) -> IndexMap<String, QuotaSnapshot> {
        let inner = self.inner.lock().unwrap();
        let mut out = IndexMap::new();
        for (name, rt) in inner.accounts.iter() {
            if let Some(q) = rt.account.quota.as_ref() {
                out.insert(
                    name.clone(),
                    compute_quota_snapshot(&self.cfg, &self.store, name, q, now_ts()),
                );
            }
        }
        out
    }

    /// 所有账号运行态 + 额度快照（面板 / API 用，不含密钥原文）。
    pub fn snapshot(&self) -> Vec<Value> {
        let now = now_f64();
        let now_i = now_ts();
        let today: HashMap<String, Value> = self
            .store
            .usage_by_account_since(now_i - 86_400)
            .into_iter()
            .filter_map(|v| {
                v.get("account")
                    .and_then(|a| a.as_str())
                    .map(|a| (a.to_string(), v.clone()))
            })
            .collect();
        let inner = self.inner.lock().unwrap();
        let mut out = Vec::new();
        for (name, rt) in inner.accounts.iter() {
            let (provider_wire, base_url, auth, proxy_policy, input_includes_cache) = self
                .cfg
                .providers
                .get(&rt.provider)
                .map(|p| {
                    (
                        p.wire.as_str(),
                        p.url(),
                        format!("{:?}", p.auth).to_lowercase(),
                        crate::network::effective_proxy_policy(p, &rt.account),
                        p.input_includes_cache,
                    )
                })
                .unwrap_or(("responses", String::new(), "bearer".into(), ProxyPolicy::Auto, true));
            let quota = rt
                .account
                .quota
                .as_ref()
                .map(|q| compute_quota_snapshot(&self.cfg, &self.store, name, q, now_i));
            let stat = today.get(name);
            out.push(json!({
                "name": name,
                "provider": rt.provider,
                "wire": provider_wire,
                "base_url": base_url,
                "auth": auth,
                "proxy_policy": match proxy_policy { ProxyPolicy::Auto => "auto", ProxyPolicy::Direct => "direct", ProxyPolicy::Proxy => "proxy" },
                "input_includes_cache": input_includes_cache,
                "state": rt.state_label(now),
                "active": rt.active,
                "max_concurrency": rt.max_concurrency,
                "weight": rt.weight,
                "cooldown_left": (rt.cooldown_until - now).max(0.0).round() as i64,
                "cooldown_reason": rt.cooldown_reason,
                "disabled_reason": rt.disabled_reason,
                "last_error": rt.last_error,
                "key_source": rt.account.key_source,
                "key_masked": rt.account.display_key,
                "rate_limit": rt.account.rate_limit.as_ref().map(|r| json!({"rpm": r.rpm, "tpm": r.tpm})),
                "served": rt.served,
                "today": stat.cloned().unwrap_or_else(|| json!({"requests":0,"ok":0,"input_tokens":0,"output_tokens":0,"cache_read_tokens":0,"weighted_units":0.0})),
                "quota": quota,
            }));
        }
        out
    }

    pub fn unavailable_detail(
        &self,
        route: &Route,
        exclude_accounts: &HashSet<String>,
        exclude_providers: &HashSet<String>,
        allowed_accounts: Option<&HashSet<String>>,
        last_error: &str,
    ) -> String {
        let now = now_f64();
        let now_i = now_ts();
        let inner = self.inner.lock().unwrap();
        let mut parts: Vec<String> = Vec::new();
        for t in &route.targets {
            if exclude_providers.contains(&t.provider) {
                parts.push(format!("{}：网络路径不可用", t.provider));
                continue;
            }
            let Some(p) = self.cfg.providers.get(&t.provider) else {
                continue;
            };
            for a in &p.accounts {
                if allowed_accounts
                    .map(|set| !set.contains(&a.name))
                    .unwrap_or(false)
                {
                    continue;
                }
                if exclude_accounts.contains(&a.name) {
                    parts.push(format!("{}：本次已尝试失败", a.name));
                    continue;
                }
                let Some(rt) = inner.accounts.get(&a.name) else {
                    continue;
                };
                let state = if rt.disabled {
                    format!("已停用({})", rt.disabled_reason)
                } else if rt.cooldown_until > now {
                    format!("冷却中 {}s({})", (rt.cooldown_until - now) as i64, rt.cooldown_reason)
                } else if rt.active > rt.max_concurrency {
                    format!(
                        "并发溢出 {} / 软上限 {}（速率桶暂不可用）",
                        rt.active, rt.max_concurrency
                    )
                } else if rt.active >= rt.max_concurrency {
                    "忙（并发达软上限，溢出受速率桶限制）".into()
                } else if let Some(q) = rt.account.quota.as_ref() {
                    let s = compute_quota_snapshot(&self.cfg, &self.store, &a.name, q, now_i);
                    format!(
                        "{} 剩余 {:.1}% ({}区)",
                        s.label,
                        s.remaining_ratio * 100.0,
                        s.zone
                    )
                } else {
                    "限速桶暂不可用".into()
                };
                parts.push(format!("{}：{}", a.name, state));
            }
        }
        if !last_error.is_empty() {
            parts.push(format!("最后错误: {last_error}"));
        }
        if parts.is_empty() {
            "无可用账号".into()
        } else {
            parts.join("；")
        }
    }

    pub fn account_snapshot(&self, name: &str) -> Option<Value> {
        self.snapshot().into_iter().find(|v| {
            v.get("name").and_then(|n| n.as_str()) == Some(name)
        })
    }
}

impl AccountRuntime {
    fn clone_for_persist(&self) -> AccountStateRow {
        AccountStateRow {
            name: self.name.clone(),
            disabled: self.disabled,
            disabled_reason: self.disabled_reason.clone(),
            cooldown_until: self.cooldown_until,
            cooldown_reason: self.cooldown_reason.clone(),
            last_error: self.last_error.clone(),
            failures: self.failures,
        }
    }
}

/// 将实时窗口周期映射到三层额度窗口。
pub fn tier_level_for_window(w: &LiveWindow) -> Option<TierLevel> {
    if w.period_seconds <= 0 {
        return None;
    }
    if w.period_seconds <= 6 * 3600 {
        Some(TierLevel::FiveHour)
    } else if w.period_seconds <= 8 * 86_400 {
        Some(TierLevel::Weekly)
    } else if w.period_seconds <= 32 * 86_400 {
        Some(TierLevel::Monthly)
    } else {
        None
    }
}

/// 实时窗口折算成三层的“相对时间进度剩余裕量”分数（范围 0..2，越大越优先）：
/// `score = 1 + 时间进度 - 已用比例`，等价于 `1 - 超出进度`。
/// 落后时间进度的账号（超出进度更小 / 剩余相对时间更多）优先调度；
/// 已超前消耗的账号分数更低，避免把新账号或某账号快速打满。
/// 只使用上游实时百分比和 reset_at，不使用本地 token × 单价估算作为调度依据。
pub fn live_tier_scores(windows: &[LiveWindow], now_wall: f64) -> [Option<f64>; 3] {
    let mut out: [Option<f64>; 3] = [None, None, None];
    for w in windows {
        let Some(level) = tier_level_for_window(w) else {
            continue;
        };
        if !w.percent.is_finite() {
            continue;
        }
        let status = w.status.to_ascii_lowercase();
        let status_bad =
            status.contains("limit") || status.contains("exhaust") || status.contains("blocked");
        let period = (w.period_seconds.max(1)) as f64;
        let used_ratio = (w.percent / 100.0).clamp(0.0, 1.0);
        let score = if status_bad {
            0.0
        } else {
            let time_progress = match w.reset_at {
                Some(reset) if (reset as f64) > now_wall => {
                    let remain = (reset as f64 - now_wall).min(period);
                    (1.0 - remain / period).clamp(0.0, 1.0)
                }
                // reset_at 异常地远于周期时按周期起点兜底
                Some(reset) if (reset as f64) - now_wall > period => 0.0,
                // 已过期/缺失 reset_at：周期尚未推进（保守按时间进度 0）
                _ => 0.0,
            };
            (1.0 + time_progress - used_ratio).clamp(0.0, 2.0)
        };
        if !score.is_finite() {
            continue;
        }
        let slot = &mut out[level as usize];
        // 同层多窗口时取最保守（最低）分数
        *slot = Some(match *slot {
            Some(prev) => prev.min(score),
            None => score,
        });
    }
    out
}

/// 6% 防偏斜同步池成员索引：分数 >= max * (1-tolerance)（相对最高值）。
pub fn tier_band_members(scores: &[Option<f64>], tolerance: f64) -> Vec<usize> {
    let max = scores
        .iter()
        .filter_map(|s| *s)
        .filter(|s| s.is_finite())
        .fold(f64::NEG_INFINITY, f64::max);
    if !(max > 0.0) {
        return Vec::new();
    }
    let threshold = max * (1.0 - tolerance);
    scores
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            s.filter(|v| v.is_finite() && *v >= threshold - 1e-9)
                .map(|_| i)
        })
        .collect()
}

/// 由实时窗口计算最差剩余比例与调度区（调度器与托盘共用）：
/// 任一窗口限流/100% 即 hard；纯展示窗口（如无周期余额）不参与，仅明确耗尽时阻断。
pub fn live_remaining(
    windows: &[LiveWindow],
    policy: &crate::config::QuotaPolicyConfig,
    q: Option<&QuotaConfig>,
) -> Option<(f64, String)> {
    if windows.is_empty() {
        return None;
    }
    let mut worst_ratio = 0.0f64;
    let mut exhausted = false;
    let mut considered = 0usize;
    for w in windows {
        if !w.percent.is_finite() {
            continue;
        }
        let st = w.status.to_ascii_lowercase();
        let status_bad = st.contains("limit") || st.contains("exhaust") || st.contains("blocked");
        if w.period_seconds <= 0 && !status_bad {
            continue;
        }
        considered += 1;
        let used_ratio = (w.percent / 100.0).clamp(0.0, 1.0);
        if used_ratio >= 1.0 - 1e-9 || status_bad {
            exhausted = true;
        }
        if used_ratio > worst_ratio {
            worst_ratio = used_ratio;
        }
    }
    if considered == 0 && !exhausted {
        return None;
    }
    let remaining = if exhausted {
        0.0
    } else {
        (1.0 - worst_ratio).clamp(0.0, 1.0)
    };
    let hard = q.and_then(|q| q.hard_floor).unwrap_or(policy.hard_floor);
    let zone = if exhausted || remaining <= hard {
        "hard"
    } else {
        "normal"
    };
    Some((remaining, zone.to_string()))
}

/// 由实时窗口计算调度状态：区/剩余来自 live_remaining，进度差取最差窗口。
fn live_state(
    windows: &[LiveWindow],
    policy: &crate::config::QuotaPolicyConfig,
    q: Option<&QuotaConfig>,
    now_wall: f64,
) -> Option<LiveState> {
    let (remaining, zone) = live_remaining(windows, policy, q)?;
    let mut worst_deficit = f64::INFINITY;
    for w in windows {
        if !w.percent.is_finite() {
            continue;
        }
        let st = w.status.to_ascii_lowercase();
        let status_bad = st.contains("limit") || st.contains("exhaust") || st.contains("blocked");
        if w.period_seconds <= 0 && !status_bad {
            continue;
        }
        let used_ratio = (w.percent / 100.0).clamp(0.0, 1.0);
        let time_progress = match w.reset_at {
            Some(reset_at) if w.period_seconds > 0 => {
                let remain = (reset_at as f64 - now_wall)
                    .max(0.0)
                    .min(w.period_seconds as f64);
                (1.0 - remain / w.period_seconds as f64).clamp(0.0, 1.0)
            }
            _ => 0.5,
        };
        let deficit = time_progress - used_ratio;
        if deficit < worst_deficit {
            worst_deficit = deficit;
        }
    }
    if worst_deficit.is_infinite() {
        worst_deficit = 0.0;
    }
    Some(LiveState {
        zone,
        deficit: worst_deficit,
        remaining_ratio: remaining,
    })
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "1" | "true" | "yes" | "on" | "compact"
    )
}

pub fn dig<'a>(obj: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = obj;
    for part in path.split('.') {
        cur = cur.get(part)?;
    }
    Some(cur)
}

fn compact_blob(body: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(instr) = body.get("instructions").and_then(|v| v.as_str()) {
        parts.push(instr.to_string());
    }
    match body.get("input") {
        Some(Value::String(s)) => parts.push(s.clone()),
        Some(Value::Array(items)) => {
            // 只取最后一条消息/输入文本
            for item in items.iter().rev() {
                if item.get("role").is_none()
                    && item.get("type").and_then(|v| v.as_str()) != Some("message")
                {
                    continue;
                }
                match item.get("content") {
                    Some(Value::String(s)) => parts.push(s.clone()),
                    Some(Value::Array(blocks)) => {
                        for b in blocks {
                            if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                                parts.push(t.to_string());
                            }
                        }
                    }
                    _ => {}
                }
                break;
            }
        }
        _ => {}
    }
    let joined = parts.join("\n");
    joined.chars().take(8000).collect()
}

fn error_tokens(body_text: &str) -> String {
    let mut parts: Vec<String> = vec![body_text.to_lowercase()];
    if let Ok(v) = serde_json::from_str::<Value>(body_text) {
        fn collect(v: &Value, out: &mut Vec<String>, depth: usize) {
            if depth > 8 || out.len() > 80 {
                return;
            }
            match v {
                Value::String(s) => {
                    if s.len() <= 500 {
                        out.push(s.to_lowercase());
                    }
                }
                Value::Array(a) => {
                    for x in a {
                        collect(x, out, depth + 1);
                    }
                }
                Value::Object(m) => {
                    for (k, val) in m {
                        out.push(k.to_lowercase());
                        collect(val, out, depth + 1);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        collect(&v, &mut out, 0);
        if !out.is_empty() {
            parts.push(out.join(" "));
        }
    }
    parts.join(" ")
}

fn window_status_bad(w: &LiveWindow) -> bool {
    let st = w.status.to_ascii_lowercase();
    st.contains("limit") || st.contains("exhaust") || st.contains("blocked")
}

fn window_exhausted(w: &LiveWindow) -> bool {
    window_status_bad(w) || (w.percent.is_finite() && w.percent >= 100.0 - 1e-9)
}

fn classify_exhausted_window(
    windows: &[LiveWindow],
    body_text: &str,
    now: i64,
) -> Option<TierLevel> {
    let exhausted: Vec<(TierLevel, &LiveWindow)> = windows
        .iter()
        .filter(|w| window_exhausted(w))
        .filter_map(|w| tier_level_for_window(w).map(|lvl| (lvl, w)))
        .collect();
    let parsed_wait = parse_reset_waits(body_text);
    if let Some(wait) = parsed_wait {
        let mut best: Option<(f64, TierLevel)> = None;
        for (lvl, w) in &exhausted {
            if let Some(reset) = w.reset_at {
                if reset > now {
                    let delta = ((reset - now) as f64 - wait).abs();
                    let tol = (wait * 0.2).max(120.0);
                    if delta <= tol && best.map(|(d, _)| delta < d).unwrap_or(true) {
                        best = Some((delta, *lvl));
                    }
                }
            }
        }
        if let Some((_, lvl)) = best {
            return Some(lvl);
        }
        // 所有窗口都健康时，也可通过 reset_at 与 resets in 匹配识别刚耗尽的窗口
        let mut best_any: Option<(f64, TierLevel)> = None;
        for w in windows {
            let (Some(lvl), Some(reset)) = (tier_level_for_window(w), w.reset_at) else {
                continue;
            };
            if reset > now {
                let delta = ((reset - now) as f64 - wait).abs();
                let tol = (wait * 0.2).max(120.0);
                if delta <= tol && best_any.map(|(d, _)| delta < d).unwrap_or(true) {
                    best_any = Some((delta, lvl));
                }
            }
        }
        if let Some((_, lvl)) = best_any {
            return Some(lvl);
        }
    }
    if let Some(only) = exhausted.first().map(|(lvl, _)| *lvl) {
        if exhausted.iter().all(|(lvl, _)| *lvl == only) {
            return Some(only);
        }
        // 多个窗口同时耗尽时选最早重置的那个
        return exhausted
            .iter()
            .min_by_key(|(_, w)| w.reset_at.unwrap_or(i64::MAX))
            .map(|(lvl, _)| *lvl);
    }
    None
}

fn preferred_window_reset(
    windows: &[LiveWindow],
    window: Option<TierLevel>,
    now: i64,
) -> Option<(TierLevel, i64)> {
    if let Some(lvl) = window {
        if let Some(w) = windows.iter().find(|w| tier_level_for_window(w) == Some(lvl)) {
            if let Some(reset) = w.reset_at {
                if reset > now {
                    return Some((lvl, reset));
                }
            }
        }
    }
    None
}

fn parse_reset_waits(text: &str) -> Option<f64> {
    // resets in 7h 42m / resets in 5m / resets after 30m
    let re_in = regex::Regex::new(
        r"(?i)resets?\s+in\s+(?:(\d+)\s*h)?\s*(?:(\d+)\s*m)?\s*(?:(\d+)\s*s)?",
    )
    .ok()?;
    if let Some(c) = re_in.captures(text) {
        let h: f64 = c.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0.0);
        let m: f64 = c.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(0.0);
        let s: f64 = c.get(3).and_then(|m| m.as_str().parse().ok()).unwrap_or(0.0);
        let total = h * 3600.0 + m * 60.0 + s;
        if total > 0.0 {
            return Some(total);
        }
    }
    let re_after =
        regex::Regex::new(r"(?i)resets?\s+after\s+(\d+)\s*(second|sec|s|minute|min|m|hour|h|day|d)")
            .ok()?;
    if let Some(c) = re_after.captures(text) {
        let value: f64 = c.get(1)?.as_str().parse().ok()?;
        let unit = c.get(2)?.as_str().to_lowercase();
        let factor = if unit.starts_with('h') {
            3600.0
        } else if unit.starts_with('m') {
            60.0
        } else if unit.starts_with('d') {
            86400.0
        } else {
            1.0
        };
        let total = value * factor;
        if total > 0.0 {
            return Some(total);
        }
    }
    None
}

fn quota_wait(body_text: &str, quota_cooldown_seconds: f64) -> f64 {
    match parse_reset_waits(body_text) {
        Some(seconds) => (seconds + 60.0).min(86400.0),
        None => quota_cooldown_seconds,
    }
}

fn human_duration(seconds: f64) -> String {
    let s = seconds.max(0.0) as i64;
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_waits_parsed() {
        assert_eq!(parse_reset_waits("GoUsageLimitError resets in 7h 42m"), Some(7.0 * 3600.0 + 42.0 * 60.0));
        assert_eq!(parse_reset_waits("resets after 2 days"), Some(172800.0));
        assert_eq!(parse_reset_waits("no info"), None);
    }

    #[test]
    fn live_remaining_maps_zones_and_skips_balance_display() {
        use crate::config::PoolConfig;
        let policy = PoolConfig::default().quota;
        let w = |percent: f64, period: i64, status: &str| LiveWindow {
            label: "w".into(),
            percent,
            reset_at: None,
            period_seconds: period,
            status: status.into(),
            raw: None,
        };
        // 60% 剩余 → normal
        let (rem, zone) = live_remaining(&[w(25.0, 18000, "ok"), w(40.0, 604800, "ok")], &policy, None).unwrap();
        assert!((rem - 0.6).abs() < 1e-9);
        assert_eq!(zone, "normal");
        // 任一窗口 100% → hard 且剩余 0
        let (rem, zone) = live_remaining(&[w(100.0, 18000, "rate-limited"), w(20.0, 604800, "ok")], &policy, None).unwrap();
        assert_eq!(rem, 0.0);
        assert_eq!(zone, "hard");
        // 剩余 10% → normal（软/渐退区已取消，仅按硬阈值阻断）
        let (_, zone) = live_remaining(&[w(90.0, 18000, "ok")], &policy, None).unwrap();
        assert_eq!(zone, "normal");
        // 纯余额展示窗口不参与；明确 exhausted 才阻断
        assert!(live_remaining(&[w(0.0, 0, "ok")], &policy, None).is_none());
        let (rem, zone) = live_remaining(&[w(0.0, 0, "exhausted")], &policy, None).unwrap();
        assert_eq!(rem, 0.0);
        assert_eq!(zone, "hard");
    }

    #[test]
    fn live_remaining_respects_pool_and_account_hard_floor() {
        use crate::config::PoolConfig;
        let w = |percent: f64| LiveWindow {
            label: "w".into(),
            percent,
            reset_at: None,
            period_seconds: 2_592_000,
            status: "ok".into(),
            raw: None,
        };
        // 月已用 86% → 剩余 14%：软阈值/渐退区已取消，仍为 normal
        let windows = [w(86.0)];
        let default_policy = PoolConfig::default().quota;
        let (rem, zone) = live_remaining(&windows, &default_policy, None).unwrap();
        assert!((rem - 0.14).abs() < 1e-9);
        assert_eq!(zone, "normal");
        // 池级硬阈值 5%：14% 剩余仍为 normal，低于硬阈值归 hard
        let mut policy = PoolConfig::default().quota;
        policy.hard_floor = 0.05;
        let (rem, zone) = live_remaining(&windows, &policy, None).unwrap();
        assert!((rem - 0.14).abs() < 1e-9);
        assert_eq!(zone, "normal");
        let (rem, zone) = live_remaining(&[w(99.0)], &default_policy, None).unwrap();
        assert!((rem - 0.01).abs() < 1e-9);
        assert_eq!(zone, "hard");
        // 账号级 hard_floor 覆盖池级默认
        let q = QuotaConfig {
            limit: 1000.0,
            period_seconds: 2_592_000,
            reset_at: None,
            initial_k: None,
            hard_floor: Some(0.2),
            model_multipliers: IndexMap::new(),
            settle_seconds: 0,
            label: None,
        };
        let (rem, zone) = live_remaining(&windows, &default_policy, Some(&q)).unwrap();
        assert!((rem - 0.14).abs() < 1e-9);
        assert_eq!(zone, "hard");
    }

    #[test]
    fn live_tier_scores_use_progress_headroom_against_time_progress() {
        let now = 1_800_000_000.0_f64;
        let w = |percent: f64, period: i64, reset_in_secs: i64, status: &str| LiveWindow {
            label: "w".into(),
            percent,
            reset_at: Some((now as i64) + reset_in_secs),
            period_seconds: period,
            status: status.into(),
            raw: None,
        };
        // 分数 = 1 + 时间进度 - 已用比例（超出进度越小/剩余相对时间越多越高）
        // 月：时间 1-10/30=0.6667，已用 0.4 → 1.2667；周：1-2.5/7=0.6429，已用 0.5 → 1.1429；
        // 5h：1-1.5/5=0.7，已用 0.8 → 0.9
        let scores = live_tier_scores(
            &[
                w(40.0, 30 * 86400, 10 * 86400, "ok"),
                w(50.0, 7 * 86400, 216000, "ok"), // 2.5 天
                w(80.0, 5 * 3600, 5400, "ok"),
            ],
            now,
        );
        assert!((scores[0].unwrap() - (1.0 + 2.0 / 3.0 - 0.4)).abs() < 1e-9, "{scores:?}");
        assert!((scores[1].unwrap() - (1.0 + (1.0 - 2.5 / 7.0) - 0.5)).abs() < 1e-9, "{scores:?}");
        assert!((scores[2].unwrap() - 0.9).abs() < 1e-9, "{scores:?}");
        // 余额展示窗口（period=0）不产生分数
        let bal = LiveWindow {
            label: "账户余额".into(),
            percent: 0.0,
            reset_at: None,
            period_seconds: 0,
            status: "ok".into(),
            raw: None,
        };
        let none = live_tier_scores(&[bal], now);
        assert!(none.iter().all(|s| s.is_none()));
        // 缺失 reset_at 时按周期兜底，不产生 inf/NaN
        let fallback = LiveWindow {
            label: "周".into(),
            percent: 30.0,
            reset_at: None,
            period_seconds: 7 * 86400,
            status: "ok".into(),
            raw: None,
        };
        let fs = live_tier_scores(&[fallback], now);
        assert!((fs[1].unwrap() - 0.7).abs() < 1e-9, "{fs:?}");
    }

    #[test]
    fn tier_band_six_percent_inclusive_relative_to_max() {
        let scores = vec![Some(10.0), Some(9.4), Some(9.39), None];
        let band = tier_band_members(&scores, TIER_BAND_TOLERANCE);
        assert_eq!(band, vec![0, 1], "9.4 is exactly 6% below max and must be included");
        let skewed = vec![Some(6.0), Some(5.4), Some(5.39)];
        assert_eq!(tier_band_members(&skewed, TIER_BAND_TOLERANCE), vec![0]);
        assert!(tier_band_members(&[Some(0.0), Some(0.0)], TIER_BAND_TOLERANCE).is_empty());
    }

    #[test]
    fn live_probe_budget_backoff_and_adaptive_ttl() {
        use crate::config;
        use crate::store::Store;
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("config.yaml");
        std::fs::write(
            &cfg_path,
            r#"
server:
  host: 127.0.0.1
  port: 0
  client_keys: [k]
  dashboard_token: t
  db_path: test.db
  default_model: m
providers:
  - name: p
    wire: responses
    base_url: http://127.0.0.1:1/v1
    auth: bearer
    accounts:
      - {name: A, api_key: good, max_concurrency: 2}
      - {name: B, api_key: good, max_concurrency: 2}
routes:
  m:
    - {provider: p, upstream_model: up}
quota_live:
  base_ttl_seconds: 300
  urgent_ttl_seconds: 60
  min_probe_interval_seconds: 30
  failure_backoff_seconds: 30
  failure_backoff_max_seconds: 120
  probes_per_minute: 50
"#,
        )
        .unwrap();
        let cfg = Arc::new(config::load(&cfg_path).unwrap());
        let store = Arc::new(Store::open(tmp.path().join("t.db")).unwrap());
        let pool = Pool::new(Arc::clone(&cfg), store);
        let qc = &cfg.quota_live;

        // 单飞 + 失败指数退避：30s -> 60s
        assert!(pool.begin_live_probe_ex("A", 1000, 300, 30, 0, false, qc));
        assert!(!pool.begin_live_probe_ex("A", 1000, 300, 30, 0, false, qc), "single-flight");
        pool.finish_live_probe("A");
        assert_eq!(pool.live_probe_failures("A"), 1);
        assert!(!pool.begin_live_probe_ex("A", 1029, 300, 30, 1, false, qc));
        assert!(pool.begin_live_probe_ex("A", 1030, 300, 30, 1, false, qc));
        pool.finish_live_probe("A");
        assert_eq!(pool.live_probe_failures("A"), 2);
        assert!(!pool.begin_live_probe_ex("A", 1089, 300, 30, 2, false, qc), "60s backoff");
        assert!(pool.begin_live_probe_ex("A", 1090, 300, 30, 2, false, qc));
        pool.finish_live_probe_success("A");
        assert_eq!(pool.live_probe_failures("A"), 0);

        // 全局每分钟预算：probes_per_minute=1 时同分钟第二个账号被拒绝，跨分钟恢复
        let mut cfg1 = (*cfg).clone();
        cfg1.quota_live.probes_per_minute = 1;
        cfg1.quota_live.min_probe_interval_seconds = 0;
        let cfg1 = Arc::new(cfg1);
        let store1 = Arc::new(Store::open(tmp.path().join("t2.db")).unwrap());
        let pool1 = Pool::new(Arc::clone(&cfg1), store1);
        let qc1 = &cfg1.quota_live;
        assert!(pool1.begin_live_probe_ex("A", 5000, 300, 30, 0, false, qc1));
        pool1.finish_live_probe_success("A");
        assert!(!pool1.begin_live_probe_ex("B", 5001, 300, 30, 0, false, qc1), "budget exhausted");
        assert!(pool1.begin_live_probe_ex("B", 5060, 300, 30, 0, false, qc1), "new minute budget");

        // 自适应 TTL：接近硬阈值/临近重置进入紧急节奏
        let policy = &cfg.pool.quota;
        let normal = vec![LiveWindow {
            label: "月".into(),
            percent: 20.0,
            reset_at: Some(1000 + 10 * 86400),
            period_seconds: 30 * 86400,
            status: "ok".into(),
            raw: None,
        }];
        pool.set_live_quota("B", normal, 1000);
        assert_eq!(pool.live_ttl_seconds("B", 1000, qc), qc.base_ttl_seconds);
        let urgent = vec![LiveWindow {
            label: "月".into(),
            percent: 99.0,
            reset_at: Some(1000 + 5 * 86400),
            period_seconds: 30 * 86400,
            status: "ok".into(),
            raw: None,
        }];
        pool.set_live_quota("B", urgent, 1000);
        let _ = policy;
        assert_eq!(pool.live_ttl_seconds("B", 1000, qc), qc.urgent_ttl_seconds);
    }

    #[test]
    fn quota_cycle_rolls_forward() {
        let q = QuotaConfig {
            limit: 100.0,
            period_seconds: 3600,
            reset_at: Some("2026-12-16T00:00:00Z".into()),
            initial_k: None,
            hard_floor: None,
            model_multipliers: IndexMap::new(),
            settle_seconds: 0,
            label: None,
        };
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-16T01:30:00Z")
            .unwrap()
            .timestamp();
        let (start, end) = quota_cycle(&q, now);
        assert_eq!(end, chrono::DateTime::parse_from_rfc3339("2026-12-16T02:00:00Z").unwrap().timestamp());
        assert_eq!(end - start, 3600);
    }
}
