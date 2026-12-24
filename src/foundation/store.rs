//! SQLite 持久化：请求记录、亲和绑定、账号冷却状态、额度读数与校准系数。

use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RequestLog {
    pub route: String,
    pub client_protocol: String,
    pub aggregation: String,
    pub agent: String,
    pub app: String,
    pub provider: String,
    pub account: String,
    pub upstream_model: String,
    pub affinity_key: String,
    pub status: i64,
    pub upstream_status: Option<i64>,
    pub stream: bool,
    pub first_token_ms: Option<i64>,
    pub duration_ms: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_create_tokens: i64,
    pub reasoning_tokens: i64,
    pub usage_estimated: bool,
    pub weighted_units: f64,
    pub new_input_tokens: i64,
    pub cost: f64,
    pub retries: i64,
    pub compact: bool,
    /// 子 Agent 请求标记：Codex `x-openai-subagent` / Claude Code `__SUBAGENT_MARKER__` 等
    #[serde(default)]
    pub subagent: bool,
    pub path: String,
    pub error: String,
    /// 尝试链：每次失败尝试与最终尝试的账号/供应商/状态/原因/耗时
    #[serde(default)]
    pub attempts: Vec<Value>,
    /// 调度决策原因（策略 / 选区 / 是否实时额度 / 亲和 / 重排 / 覆盖）
    #[serde(default)]
    pub decision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Binding {
    pub affinity_key: String,
    pub provider: String,
    pub account: String,
    pub route: String,
    pub created_at: f64,
    pub last_seen: f64,
    pub hits: i64,
    pub rebalance_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountStateRow {
    pub name: String,
    pub disabled: bool,
    pub disabled_reason: String,
    pub cooldown_until: f64,
    pub cooldown_reason: String,
    pub last_error: String,
    pub failures: i64,
}

#[derive(Debug, Clone)]
pub struct LiveQuotaSample {
    pub ts: i64,
    pub account: String,
    pub percent: f64,
    pub reset_at: Option<i64>,
    pub period_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Calibration {
    pub account: String,
    pub k: f64,
    pub samples: i64,
    pub residual: f64,
    pub updated_at: i64,
    pub last_observed: f64,
    pub last_weighted: f64,
}

pub struct Store {
    conn: Mutex<Connection>,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS requests (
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
    subagent INTEGER NOT NULL DEFAULT 0,
    path TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    attempts_json TEXT NOT NULL DEFAULT '',
    decision TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_requests_ts ON requests(ts);
CREATE INDEX IF NOT EXISTS idx_requests_account_ts ON requests(account, ts);

CREATE TABLE IF NOT EXISTS bindings (
    affinity_key TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    account TEXT NOT NULL,
    route TEXT NOT NULL,
    created_at REAL NOT NULL,
    last_seen REAL NOT NULL,
    hits INTEGER NOT NULL DEFAULT 0,
    rebalance_at REAL NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS account_state (
    name TEXT PRIMARY KEY,
    disabled INTEGER NOT NULL DEFAULT 0,
    disabled_reason TEXT NOT NULL DEFAULT '',
    cooldown_until REAL NOT NULL DEFAULT 0,
    cooldown_reason TEXT NOT NULL DEFAULT '',
    last_error TEXT NOT NULL DEFAULT '',
    failures INTEGER NOT NULL DEFAULT 0,
    updated_at REAL NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS quota_observations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account TEXT NOT NULL,
    ts INTEGER NOT NULL,
    observed_used REAL NOT NULL,
    weighted_snapshot REAL NOT NULL,
    cycle_start INTEGER NOT NULL,
    cycle_end INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_quota_obs_account ON quota_observations(account, ts);

CREATE TABLE IF NOT EXISTS quota_calibrations (
    account TEXT PRIMARY KEY,
    k REAL NOT NULL,
    samples INTEGER NOT NULL,
    residual REAL NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    last_observed REAL NOT NULL DEFAULT 0,
    last_weighted REAL NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS quota_live_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    account TEXT NOT NULL,
    window TEXT NOT NULL,
    percent REAL NOT NULL,
    reset_at INTEGER,
    period_seconds INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_qls_ts ON quota_live_samples(ts);
CREATE INDEX IF NOT EXISTS idx_qls_account_window_ts ON quota_live_samples(account, window, ts);
"#;


/// 请求日志/用量查询筛选条件（全部可选）。
#[derive(Debug, Clone, Default)]
pub struct LogFilter {
    pub start: Option<i64>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub app: Option<String>,
    /// true=成功(status<400)，false=失败
    pub ok: Option<bool>,
}

fn push_filter_sql(sql: &mut String, params: &mut Vec<SqlValue>, f: &LogFilter) {
    if let Some(start) = f.start {
        sql.push_str(" AND ts >= ?");
        params.push(start.into());
    }
    if let Some(v) = f.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND provider = ?");
        params.push(v.to_string().into());
    }
    if let Some(v) = f.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND route = ?");
        params.push(v.to_string().into());
    }
    if let Some(v) = f.app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND app = ?");
        params.push(v.to_string().into());
    }
    if let Some(ok) = f.ok {
        sql.push_str(if ok { " AND status < 400" } else { " AND status >= 400" });
    }
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).ok();
            }
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(15))?;
        conn.execute_batch(SCHEMA)?;
        let mut cols = std::collections::HashSet::new();
        if let Ok(mut stmt) = conn.prepare("PRAGMA table_info(requests)") {
            if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
                for name in rows.flatten() {
                    cols.insert(name);
                }
            }
        }
        if !cols.contains("new_input_tokens") {
            let _ = conn.execute("ALTER TABLE requests ADD COLUMN new_input_tokens INTEGER NOT NULL DEFAULT 0", []);
        }
        if !cols.contains("cost") {
            let _ = conn.execute("ALTER TABLE requests ADD COLUMN cost REAL NOT NULL DEFAULT 0", []);
        }
        if !cols.contains("app") {
            let _ = conn.execute("ALTER TABLE requests ADD COLUMN app TEXT NOT NULL DEFAULT ''", []);
        }
        if !cols.contains("attempts_json") {
            let _ = conn.execute(
                "ALTER TABLE requests ADD COLUMN attempts_json TEXT NOT NULL DEFAULT ''",
                [],
            );
        }
        if !cols.contains("decision") {
            let _ = conn.execute(
                "ALTER TABLE requests ADD COLUMN decision TEXT NOT NULL DEFAULT ''",
                [],
            );
        }
        if !cols.contains("subagent") {
            let _ = conn.execute(
                "ALTER TABLE requests ADD COLUMN subagent INTEGER NOT NULL DEFAULT 0",
                [],
            );
            // 历史请求日志未记录子 Agent 标记：升级时对已有官方原生请求的应用，
            // 将其旧池内请求一次性回填为子 Agent 聚合用量（仅用于展示 7 天对比）。
            let _ = conn.execute(
                "UPDATE requests SET subagent = 1
                 WHERE path != 'official' AND app != ''
                   AND app IN (SELECT DISTINCT app FROM requests WHERE path = 'official')",
                [],
            );
        }
        // 旧库迁移后的历史行做保守回填：成本≈归一化权重，新增输入≈总输入-缓存，应用按入站协议归类。
        let _ = conn.execute(
            "UPDATE requests SET cost = weighted_units WHERE cost = 0 AND weighted_units > 0",
            [],
        );
        let _ = conn.execute(
            "UPDATE requests SET new_input_tokens = MAX(0, input_tokens - cache_read_tokens - cache_create_tokens) WHERE new_input_tokens = 0 AND input_tokens > 0",
            [],
        );
        let _ = conn.execute(
            "UPDATE requests SET app = CASE client_protocol WHEN 'anthropic' THEN 'Anthropic' WHEN 'chat' THEN 'Chat' ELSE 'Responses' END WHERE app = ''",
            [],
        );
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn record_request(&self, r: &RequestLog) -> anyhow::Result<i64> {
        let c = self.conn.lock().unwrap();
        let attempts_json = if r.attempts.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&r.attempts).unwrap_or_default()
        };
        c.execute(
            "INSERT INTO requests (ts, route, client_protocol, aggregation, agent, app, provider, account, upstream_model,
             affinity_key, status, upstream_status, stream, first_token_ms, duration_ms, input_tokens, output_tokens,
             cache_read_tokens, cache_create_tokens, reasoning_tokens, usage_estimated, weighted_units, new_input_tokens, cost, retries, compact, subagent, path, error, attempts_json, decision)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28,?29,?30,?31)",
            params![
                now_ts(),
                r.route,
                r.client_protocol,
                r.aggregation,
                r.agent,
                r.app,
                r.provider,
                r.account,
                r.upstream_model,
                r.affinity_key,
                r.status,
                r.upstream_status,
                r.stream as i64,
                r.first_token_ms,
                r.duration_ms,
                r.input_tokens,
                r.output_tokens,
                r.cache_read_tokens,
                r.cache_create_tokens,
                r.reasoning_tokens,
                r.usage_estimated as i64,
                r.weighted_units,
                r.new_input_tokens,
                r.cost,
                r.retries,
                r.compact as i64,
                r.subagent as i64,
                r.path,
                r.error,
                attempts_json,
                r.decision,
            ],
        )?;
        Ok(c.last_insert_rowid())
    }

    // ---------------- 亲和绑定 ----------------

    pub fn get_binding(&self, affinity_key: &str, ttl: i64) -> Option<Binding> {
        if affinity_key.is_empty() {
            return None;
        }
        let c = self.conn.lock().unwrap();
        let row = c
            .query_row(
                "SELECT affinity_key, provider, account, route, created_at, last_seen, hits, rebalance_at FROM bindings WHERE affinity_key=?1",
                params![affinity_key],
                |row| {
                    Ok(Binding {
                        affinity_key: row.get(0)?,
                        provider: row.get(1)?,
                        account: row.get(2)?,
                        route: row.get(3)?,
                        created_at: row.get(4)?,
                        last_seen: row.get(5)?,
                        hits: row.get(6)?,
                        rebalance_at: row.get(7)?,
                    })
                },
            )
            .optional()
            .ok()??;
        if ttl > 0 && now_f64() - row.last_seen > ttl as f64 {
            return None;
        }
        Some(row)
    }

    pub fn touch_binding(&self, affinity_key: &str, provider: &str, account: &str, route: &str) {
        if affinity_key.is_empty() {
            return;
        }
        let now = now_f64();
        let c = self.conn.lock().unwrap();
        let _ = c.execute(
            "INSERT INTO bindings (affinity_key, provider, account, route, created_at, last_seen, hits)
             VALUES (?1,?2,?3,?4,?5,?5,1)
             ON CONFLICT(affinity_key) DO UPDATE SET
                last_seen=excluded.last_seen, hits=hits+1,
                provider=excluded.provider, account=excluded.account, route=excluded.route",
            params![affinity_key, provider, account, route, now],
        );
    }

    pub fn mark_rebalance(&self, affinity_key: &str, provider: &str, account: &str, route: &str, ttl: i64) {
        if affinity_key.is_empty() {
            return;
        }
        let now = now_f64();
        let c = self.conn.lock().unwrap();
        let _ = c.execute(
            "INSERT INTO bindings (affinity_key, provider, account, route, created_at, last_seen, hits, rebalance_at)
             VALUES (?1,?2,?3,?4,?5,?5,0,?6)
             ON CONFLICT(affinity_key) DO UPDATE SET rebalance_at=excluded.rebalance_at",
            params![affinity_key, provider, account, route, now, now + ttl.max(0) as f64],
        );
    }

    pub fn take_rebalance(&self, affinity_key: &str) -> bool {
        if affinity_key.is_empty() {
            return false;
        }
        let now = now_f64();
        let c = self.conn.lock().unwrap();
        c.execute(
            "UPDATE bindings SET rebalance_at=0 WHERE affinity_key=?1 AND rebalance_at>=?2",
            params![affinity_key, now],
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    }

    pub fn clear_bindings(&self) -> usize {
        let c = self.conn.lock().unwrap();
        c.execute("DELETE FROM bindings", []).unwrap_or(0)
    }

    pub fn bindings(&self, limit: i64) -> Vec<Value> {
        let c = self.conn.lock().unwrap();
        let mut stmt = match c.prepare("SELECT affinity_key, provider, account, route, created_at, last_seen, hits, rebalance_at FROM bindings ORDER BY last_seen DESC LIMIT ?1") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map(params![limit], |row| {
            let rebalance_at: f64 = row.get(7)?;
            Ok(json!({
                "affinity_key": row.get::<_, String>(0)?,
                "provider": row.get::<_, String>(1)?,
                "account": row.get::<_, String>(2)?,
                "route": row.get::<_, String>(3)?,
                "created_at": row.get::<_, f64>(4)?,
                "last_seen": row.get::<_, f64>(5)?,
                "hits": row.get::<_, i64>(6)?,
                "rebalance_pending": rebalance_at >= now_f64(),
            }))
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        rows.filter_map(|r| r.ok()).collect()
    }

    // ---------------- 账号状态 ----------------

    pub fn save_account_state(&self, s: &AccountStateRow) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute(
            "INSERT INTO account_state (name, disabled, disabled_reason, cooldown_until, cooldown_reason, last_error, failures, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(name) DO UPDATE SET
               disabled=excluded.disabled, disabled_reason=excluded.disabled_reason,
               cooldown_until=excluded.cooldown_until, cooldown_reason=excluded.cooldown_reason,
               last_error=excluded.last_error, failures=excluded.failures, updated_at=excluded.updated_at",
            params![
                s.name,
                s.disabled as i64,
                s.disabled_reason,
                s.cooldown_until,
                s.cooldown_reason,
                s.last_error,
                s.failures,
                now_f64()
            ],
        );
    }

    pub fn load_account_states(&self) -> Vec<AccountStateRow> {
        let c = self.conn.lock().unwrap();
        let mut stmt = match c.prepare("SELECT name, disabled, disabled_reason, cooldown_until, cooldown_reason, last_error, failures FROM account_state") {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map([], |row| {
            Ok(AccountStateRow {
                name: row.get(0)?,
                disabled: row.get::<_, i64>(1)? != 0,
                disabled_reason: row.get(2)?,
                cooldown_until: row.get(3)?,
                cooldown_reason: row.get(4)?,
                last_error: row.get(5)?,
                failures: row.get(6)?,
            })
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        rows.filter_map(|r| r.ok()).collect()
    }

    // ---------------- 统计 / 请求查询 ----------------

    pub fn recent_requests(&self, limit: i64) -> Vec<Value> {
        self.recent_requests_filtered(limit, &LogFilter::default())
    }

    pub fn recent_requests_filtered(&self, limit: i64, filter: &LogFilter) -> Vec<Value> {
        let c = self.conn.lock().unwrap();
        let mut sql = String::from(
            "SELECT id, ts, route, client_protocol, aggregation, agent, provider, account, upstream_model, affinity_key,
                    status, upstream_status, stream, first_token_ms, duration_ms, input_tokens, output_tokens,
                    cache_read_tokens, cache_create_tokens, reasoning_tokens, usage_estimated, weighted_units,
                    retries, compact, path, error, new_input_tokens, cost, app, attempts_json, decision
             FROM requests WHERE 1=1",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        push_filter_sql(&mut sql, &mut params, filter);
        sql.push_str(" ORDER BY ts DESC, id DESC LIMIT ?");
        params.push((limit.max(1) as i64).into());
        let mut stmt = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map(params_from_iter(params), |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?,
                "ts": row.get::<_, i64>(1)?,
                "route": row.get::<_, String>(2)?,
                "client_protocol": row.get::<_, String>(3)?,
                "aggregation": row.get::<_, String>(4)?,
                "agent": row.get::<_, String>(5)?,
                "provider": row.get::<_, String>(6)?,
                "account": row.get::<_, String>(7)?,
                "upstream_model": row.get::<_, String>(8)?,
                "affinity_key": row.get::<_, String>(9)?,
                "status": row.get::<_, i64>(10)?,
                "upstream_status": row.get::<_, Option<i64>>(11)?,
                "stream": row.get::<_, i64>(12)? != 0,
                "first_token_ms": row.get::<_, Option<i64>>(13)?,
                "duration_ms": row.get::<_, i64>(14)?,
                "input_tokens": row.get::<_, i64>(15)?,
                "output_tokens": row.get::<_, i64>(16)?,
                "cache_read_tokens": row.get::<_, i64>(17)?,
                "cache_create_tokens": row.get::<_, i64>(18)?,
                "reasoning_tokens": row.get::<_, i64>(19)?,
                "usage_estimated": row.get::<_, i64>(20)? != 0,
                "weighted_units": row.get::<_, f64>(21)?,
                "retries": row.get::<_, i64>(22)?,
                "compact": row.get::<_, i64>(23)? != 0,
                "path": row.get::<_, String>(24)?,
                "error": row.get::<_, String>(25)?,
                "new_input_tokens": row.get::<_, i64>(26)?,
                "cost": row.get::<_, f64>(27)?,
                "app": row.get::<_, String>(28)?,
                "attempts": serde_json::from_str::<Value>(&row.get::<_, String>(29)?)
                    .unwrap_or_else(|_| json!([])),
                "decision": row.get::<_, String>(30)?,
            }))
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        rows.filter_map(|r| r.ok()).collect()
    }

    pub fn stats_since(&self, since_ts: i64) -> Value {
        self.stats_filtered(&LogFilter { start: Some(since_ts), ..Default::default() })
    }

    pub fn stats_filtered(&self, filter: &LogFilter) -> Value {
        let c = self.conn.lock().unwrap();
        let mut sql = String::from(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN status < 400 THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN status >= 400 THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0),
                    COALESCE(SUM(cache_read_tokens),0), COALESCE(SUM(cache_create_tokens),0),
                    COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(weighted_units),0.0),
                    COALESCE(AVG(CASE WHEN status < 400 THEN duration_ms END),0.0),
                    COALESCE(AVG(CASE WHEN first_token_ms IS NOT NULL THEN first_token_ms END),0.0),
                    COALESCE(SUM(cost),0.0), COALESCE(SUM(new_input_tokens),0),
                    COALESCE(SUM(CASE WHEN usage_estimated = 0 THEN input_tokens ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN usage_estimated = 0 THEN cache_read_tokens ELSE 0 END),0)
             FROM requests WHERE 1=1",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        push_filter_sql(&mut sql, &mut params, filter);
        c.query_row(&sql, params_from_iter(params), |row| {
            let total: i64 = row.get(0)?;
            let ok: i64 = row.get(1)?;
            let inp: i64 = row.get(3)?;
            let cached: i64 = row.get(5)?;
            let rated_in: i64 = row.get(13)?;
            let rated_cached: i64 = row.get(14)?;
            Ok(json!({
                "requests": total,
                "ok": ok,
                "errors": row.get::<_, i64>(2)?,
                "input_tokens": inp,
                "new_input_tokens": row.get::<_, i64>(12)?,
                "output_tokens": row.get::<_, i64>(4)?,
                "tokens": inp + row.get::<_, i64>(4)?,
                "cache_read_tokens": cached,
                "cache_create_tokens": row.get::<_, i64>(6)?,
                "reasoning_tokens": row.get::<_, i64>(7)?,
                "weighted_units": row.get::<_, f64>(8)?,
                "cost": row.get::<_, f64>(11)?,
                "avg_duration_ms": row.get::<_, f64>(9)?,
                "avg_ttft_ms": row.get::<_, f64>(10)?,
                "cache_hit_rate": if rated_in > 0 { rated_cached as f64 / rated_in as f64 } else { 0.0 },
            }))
        })
        .unwrap_or_else(|_| json!({}))
    }

    /// 按 provider / model(route) / app / account 聚合区间用量与性能指标。
    pub fn usage_breakdown(&self, group_by: &str, filter: &LogFilter) -> Vec<Value> {
        let col = match group_by {
            "provider" => "provider",
            "model" => "route",
            "app" => "app",
            "account" => "account",
            _ => return Vec::new(),
        };
        let c = self.conn.lock().unwrap();
        let mut sql = format!(
            "SELECT {col} AS k, COUNT(*), COALESCE(SUM(CASE WHEN status < 400 THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN status >= 400 THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(cost),0.0), COALESCE(SUM(weighted_units),0.0),
                    COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0),
                    COALESCE(SUM(cache_read_tokens),0), COALESCE(SUM(cache_create_tokens),0),
                    COALESCE(SUM(new_input_tokens),0),
                    COALESCE(SUM(CASE WHEN status < 400 AND duration_ms > COALESCE(first_token_ms,0)
                                      THEN duration_ms - COALESCE(first_token_ms,0) ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN first_token_ms IS NOT NULL THEN first_token_ms ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN first_token_ms IS NOT NULL THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN usage_estimated = 0 THEN input_tokens ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN usage_estimated = 0 THEN cache_read_tokens ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN usage_estimated = 0 AND status < 400 AND duration_ms > COALESCE(first_token_ms,0)
                                      THEN duration_ms - COALESCE(first_token_ms,0) ELSE 0 END),0),
                    COALESCE(SUM(CASE WHEN usage_estimated = 0 THEN output_tokens ELSE 0 END),0)
             FROM requests WHERE 1=1"
        );
        let mut params: Vec<SqlValue> = Vec::new();
        push_filter_sql(&mut sql, &mut params, filter);
        sql.push_str(" GROUP BY k ORDER BY 5 DESC, 2 DESC");
        let mut stmt = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = match stmt.query_map(params_from_iter(params), |row| {
            let key: String = row.get(0)?;
            let requests: i64 = row.get(1)?;
            let ok: i64 = row.get(2)?;
            let errors: i64 = row.get(3)?;
            let cost: f64 = row.get(4)?;
            let weighted_units: f64 = row.get(5)?;
            let input_tokens: i64 = row.get(6)?;
            let output_tokens: i64 = row.get(7)?;
            let cache_read_tokens: i64 = row.get(8)?;
            let cache_create_tokens: i64 = row.get(9)?;
            let new_input_tokens: i64 = row.get(10)?;
            let ttft_sum: i64 = row.get(12)?;
            let ttft_count: i64 = row.get(13)?;
            let rated_in: i64 = row.get(14)?;
            let rated_cached: i64 = row.get(15)?;
            let rated_gen_ms: i64 = row.get(16)?;
            let rated_output_tokens: i64 = row.get(17)?;
            let cache_hit_rate = if rated_in > 0 {
                rated_cached as f64 / rated_in as f64
            } else {
                0.0
            };
            let success_rate = if requests > 0 {
                ok as f64 / requests as f64
            } else {
                0.0
            };
            let speed_tps = if rated_output_tokens > 0 && rated_gen_ms > 0 {
                Some(rated_output_tokens as f64 / (rated_gen_ms as f64 / 1000.0))
            } else {
                None
            };
            let avg_ttft_ms = if ttft_count > 0 {
                Some(ttft_sum as f64 / ttft_count as f64)
            } else {
                None
            };
            Ok(json!({
                "key": key,
                "requests": requests,
                "ok": ok,
                "errors": errors,
                "cost": cost,
                "weighted_units": weighted_units,
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
                "tokens": input_tokens + output_tokens,
                "new_input_tokens": new_input_tokens,
                "cache_read_tokens": cache_read_tokens,
                "cache_create_tokens": cache_create_tokens,
                "cache_hit_rate": cache_hit_rate,
                "success_rate": success_rate,
                "speed_tps": speed_tps,
                "avg_ttft_ms": avg_ttft_ms,
            }))
        }) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        rows.filter_map(|r| r.ok()).collect()
    }

    pub fn usage_by_account_since(&self, since_ts: i64) -> Vec<Value> {
        let c = self.conn.lock().unwrap();
        let mut stmt = match c.prepare(
            "SELECT account, provider, COUNT(*), COALESCE(SUM(CASE WHEN status < 400 THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cache_read_tokens),0),
                    COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(weighted_units),0.0)
             FROM requests WHERE ts >= ?1 GROUP BY account, provider ORDER BY weighted_units DESC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(params![since_ts], |row| {
            Ok(json!({
                "account": row.get::<_, String>(0)?,
                "provider": row.get::<_, String>(1)?,
                "requests": row.get::<_, i64>(2)?,
                "ok": row.get::<_, i64>(3)?,
                "input_tokens": row.get::<_, i64>(4)?,
                "output_tokens": row.get::<_, i64>(5)?,
                "cache_read_tokens": row.get::<_, i64>(6)?,
                "reasoning_tokens": row.get::<_, i64>(7)?,
                "weighted_units": row.get::<_, f64>(8)?,
            }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    pub fn hourly_usage_since(&self, since_ts: i64) -> Vec<Value> {
        let c = self.conn.lock().unwrap();
        let mut stmt = match c.prepare(
            "SELECT (ts / 3600) * 3600 AS hour, COUNT(*), COALESCE(SUM(weighted_units),0.0),
                    COALESCE(SUM(input_tokens + output_tokens),0)
             FROM requests WHERE ts >= ?1 GROUP BY hour ORDER BY hour ASC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(params![since_ts], |row| {
            Ok(json!({
                "hour": row.get::<_, i64>(0)?,
                "requests": row.get::<_, i64>(1)?,
                "weighted_units": row.get::<_, f64>(2)?,
                "tokens": row.get::<_, i64>(3)?,
            }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    pub fn today_by_account(&self) -> Vec<Value> {
        // 以本地零点对齐的近似：取最近 24h 的日内统计即可（面板展示用）
        let since = now_ts() - 86_400;
        self.usage_by_account_since(since)
    }

    /// 指定账号在时间区间 [start, end) 的归一化额度加权和。
    pub fn weighted_units_between(&self, account: &str, start: i64, end: i64) -> f64 {
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT COALESCE(SUM(weighted_units), 0.0) FROM requests WHERE account=?1 AND ts >= ?2 AND ts < ?3 AND usage_estimated = 0",
            params![account, start, end],
            |row| row.get::<_, f64>(0),
        )
        .unwrap_or(0.0)
    }

    /// 所有账号最近请求的额度统计（用于统一用量池）。
    pub fn weighted_units_all_between(&self, start: i64, end: i64) -> f64 {
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT COALESCE(SUM(weighted_units), 0.0) FROM requests WHERE ts >= ?1 AND ts < ?2 AND account != '' AND usage_estimated = 0",
            params![start, end],
            |row| row.get::<_, f64>(0),
        )
        .unwrap_or(0.0)
    }

    // ---------------- 额度观测与校准 ----------------

    pub fn add_quota_observation(
        &self,
        account: &str,
        ts: i64,
        observed_used: f64,
        weighted_snapshot: f64,
        cycle_start: i64,
        cycle_end: i64,
    ) -> Calibration {
        let c = self.conn.lock().unwrap();
        let _ = c.execute(
            "INSERT INTO quota_observations (account, ts, observed_used, weighted_snapshot, cycle_start, cycle_end)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![account, ts, observed_used, weighted_snapshot, cycle_start, cycle_end],
        );
        // 读取最近 100 条观测，按过原点的最小二乘拟合 k: observed ≈ k * weighted
        let mut stmt = match c.prepare(
            "SELECT observed_used, weighted_snapshot FROM quota_observations WHERE account=?1 ORDER BY id DESC LIMIT 100",
        ) {
            Ok(s) => s,
            Err(_) => {
                return Calibration {
                    account: account.to_string(),
                    k: 1.0,
                    samples: 0,
                    residual: 0.0,
                    updated_at: now_ts(),
                    last_observed: observed_used,
                    last_weighted: weighted_snapshot,
                }
            }
        };
        let rows: Vec<(f64, f64)> = stmt
            .query_map(params![account], |row| Ok((row.get::<_, f64>(0)?, row.get::<_, f64>(1)?)))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default();
        let denom: f64 = rows.iter().map(|(_, w)| w * w).sum();
        let numer: f64 = rows.iter().map(|(m, w)| m * w).sum();
        let k = if denom > 1e-18 && numer > 0.0 {
            (numer / denom).clamp(1e-9, 1e9)
        } else {
            1.0
        };
        // 残差（相对 RMS 误差），样本太少时为 0
        let residual = if rows.len() >= 2 {
            let sum_sq: f64 = rows
                .iter()
                .map(|(m, w)| {
                    let e = m - k * w;
                    e * e
                })
                .sum();
            (sum_sq / rows.len() as f64).sqrt()
        } else {
            0.0
        };
        let cal = Calibration {
            account: account.to_string(),
            k,
            samples: rows.len() as i64,
            residual,
            updated_at: now_ts(),
            last_observed: observed_used,
            last_weighted: weighted_snapshot,
        };
        let _ = c.execute(
            "INSERT INTO quota_calibrations (account, k, samples, residual, updated_at, last_observed, last_weighted)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(account) DO UPDATE SET
               k=excluded.k, samples=excluded.samples, residual=excluded.residual,
               updated_at=excluded.updated_at, last_observed=excluded.last_observed, last_weighted=excluded.last_weighted",
            params![
                account,
                cal.k,
                cal.samples,
                cal.residual,
                cal.updated_at,
                cal.last_observed,
                cal.last_weighted
            ],
        );
        cal
    }

    pub fn get_calibration(&self, account: &str) -> Option<Calibration> {
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT account, k, samples, residual, updated_at, last_observed, last_weighted FROM quota_calibrations WHERE account=?1",
            params![account],
            |row| {
                Ok(Calibration {
                    account: row.get(0)?,
                    k: row.get(1)?,
                    samples: row.get(2)?,
                    residual: row.get(3)?,
                    updated_at: row.get(4)?,
                    last_observed: row.get(5)?,
                    last_weighted: row.get(6)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn quota_observation_count(&self, account: &str) -> i64 {
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT COUNT(*) FROM quota_observations WHERE account=?1",
            params![account],
            |row| row.get(0),
        )
        .unwrap_or(0)
    }

    pub fn reset_calibration(&self, account: &str) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("DELETE FROM quota_observations WHERE account=?1", params![account]);
        let _ = c.execute("DELETE FROM quota_calibrations WHERE account=?1", params![account]);
    }

    /// 记录一次实时额度探测样本（用于资源池使用进度时间序列）。
    pub fn add_live_quota_sample(
        &self,
        account: &str,
        window: &str,
        percent: f64,
        reset_at: Option<i64>,
        period_seconds: i64,
        ts: i64,
    ) {
        let c = self.conn.lock().unwrap();
        let _ = c.execute(
            "INSERT INTO quota_live_samples (ts, account, window, percent, reset_at, period_seconds)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![ts, account, window, percent, reset_at, period_seconds],
        );
    }

    pub fn live_quota_samples(&self, windows: &[&str], since: i64) -> Vec<LiveQuotaSample> {
        let c = self.conn.lock().unwrap();
        let mut out = Vec::new();
        for w in windows {
            let mut stmt = match c.prepare(
                "SELECT ts, account, percent, reset_at, period_seconds FROM quota_live_samples
                 WHERE window=?1 AND ts>=?2 ORDER BY ts ASC",
            ) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let rows = stmt.query_map(params![*w, since], |row| {
                Ok(LiveQuotaSample {
                    ts: row.get(0)?,
                    account: row.get(1)?,
                    percent: row.get(2)?,
                    reset_at: row.get(3)?,
                    period_seconds: row.get(4)?,
                })
            });
            if let Ok(rows) = rows {
                out.extend(rows.flatten());
            }
        }
        out.sort_by_key(|s| s.ts);
        out
    }

    pub fn prune_live_quota_samples(&self, before: i64) -> usize {
        let c = self.conn.lock().unwrap();
        c.execute("DELETE FROM quota_live_samples WHERE ts < ?1", params![before])
            .unwrap_or(0)
    }

    /// 按时间桶 × 账号聚合用量（桶大小由调用方按范围选择）。
    pub fn usage_by_bucket(&self, start: i64, bucket_seconds: i64, filter: &LogFilter) -> Vec<Value> {
        let bucket = bucket_seconds.max(1);
        let c = self.conn.lock().unwrap();
        let mut sql = String::from(
            "SELECT (ts - ?) / ? AS bucket, account, provider, COUNT(*),
                    COALESCE(SUM(CASE WHEN status < 400 THEN 1 ELSE 0 END),0),
                    COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0),
                    COALESCE(SUM(cache_read_tokens),0), COALESCE(SUM(cache_create_tokens),0),
                    COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(weighted_units),0.0),
                    COALESCE(SUM(cost),0.0), COALESCE(SUM(new_input_tokens),0)
             FROM requests WHERE ts >= ? AND account != ''",
        );
        let mut params: Vec<SqlValue> = vec![start.into(), bucket.into(), start.into()];
        let mut f = filter.clone();
        f.start = None;
        f.ok = None;
        push_filter_sql(&mut sql, &mut params, &f);
        sql.push_str(" GROUP BY bucket, account, provider ORDER BY bucket ASC, weighted_units DESC");
        let mut stmt = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(params_from_iter(params), |row| {
            let input: i64 = row.get(5)?;
            let output: i64 = row.get(6)?;
            Ok(json!({
                "bucket": row.get::<_, i64>(0)?,
                "account": row.get::<_, String>(1)?,
                "provider": row.get::<_, String>(2)?,
                "requests": row.get::<_, i64>(3)?,
                "ok": row.get::<_, i64>(4)?,
                "input_tokens": input,
                "output_tokens": output,
                "tokens": input + output,
                "cache_read_tokens": row.get::<_, i64>(7)?,
                "cache_create_tokens": row.get::<_, i64>(8)?,
                "reasoning_tokens": row.get::<_, i64>(9)?,
                "weighted_units": row.get::<_, f64>(10)?,
                "cost": row.get::<_, f64>(11)?,
                "new_input_tokens": row.get::<_, i64>(12)?,
            }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    /// 按自然月 × 账号聚合用量（本地时区）。
    pub fn usage_by_month(&self, filter: &LogFilter) -> Vec<Value> {
        let c = self.conn.lock().unwrap();
        let mut sql = String::from(
            "SELECT strftime('%Y-%m', ts, 'unixepoch', 'localtime') AS month, account, provider,
                    COUNT(*), COALESCE(SUM(input_tokens + output_tokens),0),
                    COALESCE(SUM(weighted_units),0.0), COALESCE(SUM(cost),0.0)
             FROM requests WHERE account != ''",
        );
        let mut params: Vec<SqlValue> = Vec::new();
        let mut f = filter.clone();
        f.start = None;
        f.ok = None;
        push_filter_sql(&mut sql, &mut params, &f);
        sql.push_str(" GROUP BY month, account, provider ORDER BY month ASC, weighted_units DESC");
        let mut stmt = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(params_from_iter(params), |row| {
            Ok(json!({
                "month": row.get::<_, String>(0)?,
                "account": row.get::<_, String>(1)?,
                "provider": row.get::<_, String>(2)?,
                "requests": row.get::<_, i64>(3)?,
                "tokens": row.get::<_, i64>(4)?,
                "weighted_units": row.get::<_, f64>(5)?,
                "cost": row.get::<_, f64>(6)?,
            }))
        })
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    pub fn distinct_apps(&self) -> Vec<String> {
        let c = self.conn.lock().unwrap();
        let mut stmt = match c.prepare(
            "SELECT DISTINCT app FROM requests WHERE app != '' ORDER BY app ASC",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map([], |row| row.get::<_, String>(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    /// 最近一段时间请求日志里出现过的模型路由，可按客户端 app / 供应商筛选。
    /// 官方模型（如 gpt-6.3-astra）也以 route 记录在日志里，用于补齐模型筛选列表。
    pub fn recent_log_models(
        &self,
        since: i64,
        app: Option<&str>,
        provider: Option<&str>,
        limit: i64,
    ) -> Vec<String> {
        let c = self.conn.lock().unwrap();
        let mut sql = String::from(
            "SELECT route, MAX(ts) AS last_ts FROM requests WHERE ts >= ?1 AND route != ''",
        );
        let mut param_values: Vec<SqlValue> = vec![since.into()];
        if let Some(app) = app.map(str::trim).filter(|s| !s.is_empty()) {
            param_values.push(app.to_string().into());
            sql.push_str(&format!(" AND app = ?{}", param_values.len()));
        }
        if let Some(provider) = provider.map(str::trim).filter(|s| !s.is_empty()) {
            param_values.push(provider.to_string().into());
            sql.push_str(&format!(" AND provider = ?{}", param_values.len()));
        }
        param_values.push(limit.clamp(1, 500).into());
        sql.push_str(&format!(
            " GROUP BY route ORDER BY last_ts DESC LIMIT ?{}",
            param_values.len()
        ));
        let mut stmt = match c.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        stmt.query_map(params_from_iter(param_values), |row| row.get::<_, String>(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    }

    /// Tierbend 模式用量对比：主 Agent 官方原生模型请求（`path = 'official'` 且非子 Agent）
    /// 与子 Agent 使用聚合模型的请求（`path != 'official'` 且 `subagent = 1`）。
    /// 主 Agent 直接使用聚合模型的请求不计入聚合接口统计。
    pub fn usage_comparison_since(&self, app: &str, since: i64) -> Value {
        self.usage_comparison_since_apps(&[app], since)
    }

    /// 多应用合并的 Tierbend 模式用量对比（例如 Claude Code + Claude Desktop 共用官方额度）。
    pub fn usage_comparison_since_apps(&self, apps: &[&str], since: i64) -> Value {
        if apps.is_empty() {
            return json!({
                "native_tokens": 0,
                "native_requests": 0,
                "pool_tokens": 0,
                "pool_requests": 0,
            });
        }
        let placeholders: Vec<String> = (0..apps.len()).map(|i| format!("?{}", i + 2)).collect();
        let sql = format!(
            "SELECT
                COALESCE(SUM(CASE WHEN path = 'official' AND subagent = 0 THEN input_tokens + output_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN path = 'official' AND subagent = 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN path != 'official' AND subagent = 1 THEN input_tokens + output_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN path != 'official' AND subagent = 1 THEN 1 ELSE 0 END), 0)
             FROM requests WHERE ts >= ?1 AND app IN ({})",
            placeholders.join(", ")
        );
        let c = self.conn.lock().unwrap();
        let mut param_values: Vec<Box<dyn rusqlite::ToSql>> = Vec::with_capacity(apps.len() + 1);
        param_values.push(Box::new(since));
        for app in apps {
            param_values.push(Box::new(app.to_string()));
        }
        let row = c.query_row(
            &sql,
            rusqlite::params_from_iter(param_values.iter().map(|p| p.as_ref())),
            |row| {
                Ok(json!({
                    "native_tokens": row.get::<_, i64>(0)?,
                    "native_requests": row.get::<_, i64>(1)?,
                    "pool_tokens": row.get::<_, i64>(2)?,
                    "pool_requests": row.get::<_, i64>(3)?,
                }))
            },
        );
        row.unwrap_or_else(|_| {
            json!({
                "native_tokens": 0,
                "native_requests": 0,
                "pool_tokens": 0,
                "pool_requests": 0,
            })
        })
    }

    /// 按 Agent 分组的 Tierbend 模式用量（官方原生主 Agent + 聚合子 Agent），仅返回有 token 流量的 Agent。
    /// 结果按总 token 从低到高排序，供用量页柱子绘制直接使用。
    pub fn usage_comparison_by_app_since(&self, since: i64) -> Vec<Value> {
        let c = self.conn.lock().unwrap();
        let Ok(mut stmt) = c.prepare(
            "SELECT app,
                COALESCE(SUM(CASE WHEN path = 'official' AND subagent = 0 THEN input_tokens + output_tokens ELSE 0 END), 0) AS native_tokens,
                COALESCE(SUM(CASE WHEN path = 'official' AND subagent = 0 THEN 1 ELSE 0 END), 0) AS native_requests,
                COALESCE(SUM(CASE WHEN path != 'official' AND subagent = 1 THEN input_tokens + output_tokens ELSE 0 END), 0) AS pool_tokens,
                COALESCE(SUM(CASE WHEN path != 'official' AND subagent = 1 THEN 1 ELSE 0 END), 0) AS pool_requests
             FROM requests
             WHERE ts >= ?1 AND app != ''
               AND ((path = 'official' AND subagent = 0) OR (path != 'official' AND subagent = 1))
             GROUP BY app
             ORDER BY (native_tokens + pool_tokens) ASC, app ASC",
        ) else {
            return Vec::new();
        };
        let rows = stmt.query_map(params![since], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        });
        let Ok(rows) = rows else {
            return Vec::new();
        };
        rows.filter_map(|r| r.ok())
            .filter(|(_, native_tokens, _, pool_tokens, _)| native_tokens + pool_tokens > 0)
            .map(|(app, native_tokens, native_requests, pool_tokens, pool_requests)| {
                json!({
                    "app": app,
                    "native_tokens": native_tokens,
                    "native_requests": native_requests,
                    "pool_tokens": pool_tokens,
                    "pool_requests": pool_requests,
                })
            })
            .collect()
    }

    /// 按时间桶 × Agent 分组统计 Tierbend 模式用量（官方原生主 Agent + 聚合子 Agent）。
    /// 返回的 `bucket` 为距 `start` 的桶序号，供时间序列折线图按槽位直接映射。
    pub fn usage_comparison_buckets_since(
        &self,
        start: i64,
        end: i64,
        bucket_seconds: i64,
    ) -> Vec<Value> {
        let bucket = bucket_seconds.max(1);
        let c = self.conn.lock().unwrap();
        let Ok(mut stmt) = c.prepare(
            "SELECT (ts - ?1) / ?2 AS bucket, app,
                COALESCE(SUM(CASE WHEN path = 'official' AND subagent = 0 THEN input_tokens + output_tokens ELSE 0 END), 0) AS native_tokens,
                COALESCE(SUM(CASE WHEN path = 'official' AND subagent = 0 THEN 1 ELSE 0 END), 0) AS native_requests,
                COALESCE(SUM(CASE WHEN path != 'official' AND subagent = 1 THEN input_tokens + output_tokens ELSE 0 END), 0) AS pool_tokens,
                COALESCE(SUM(CASE WHEN path != 'official' AND subagent = 1 THEN 1 ELSE 0 END), 0) AS pool_requests
             FROM requests
             WHERE ts >= ?1 AND ts < ?3 AND app != ''
               AND ((path = 'official' AND subagent = 0) OR (path != 'official' AND subagent = 1))
             GROUP BY bucket, app
             ORDER BY bucket ASC, app ASC",
        ) else {
            return Vec::new();
        };
        let rows = stmt.query_map(params![start, bucket, end], |row| {
            Ok(json!({
                "bucket": row.get::<_, i64>(0)?,
                "app": row.get::<_, String>(1)?,
                "native_tokens": row.get::<_, i64>(2)?,
                "native_requests": row.get::<_, i64>(3)?,
                "pool_tokens": row.get::<_, i64>(4)?,
                "pool_requests": row.get::<_, i64>(5)?,
            }))
        });
        rows.map(|r| r.filter_map(|x| x.ok()).collect())
            .unwrap_or_default()
    }

    pub fn weighted_units_all_since(&self, since: i64) -> f64 {
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT COALESCE(SUM(weighted_units),0.0) FROM requests WHERE ts >= ?1 AND account != '' AND usage_estimated = 0",
            params![since],
            |row| row.get::<_, f64>(0),
        )
        .unwrap_or(0.0)
    }

    pub fn count_requests_since(&self, since: i64) -> i64 {
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT COUNT(*) FROM requests WHERE ts >= ?1",
            params![since],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0)
    }

    pub fn prune_requests(&self, keep_days: i64) -> usize {
        if keep_days <= 0 {
            return 0;
        }
        let cutoff = now_ts() - keep_days * 86_400;
        let c = self.conn.lock().unwrap();
        c.execute("DELETE FROM requests WHERE ts < ?1", params![cutoff])
            .unwrap_or(0)
    }

    /// 健康检查用：探测数据库是否可读。
    pub fn ping(&self) -> bool {
        let c = self.conn.lock().unwrap();
        c.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
            .map(|v| v == 1)
            .unwrap_or(false)
    }
}
