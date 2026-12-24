//! 用量/成本分析：区间堆叠柱、KPI 汇总、按月的进度视图（支持供应商/模型/应用筛选）。

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, Local, TimeZone};
use serde_json::{json, Map, Value};

use crate::config::Config;
use crate::runtime::Pool;
use crate::store::{now_ts, LogFilter, Store};

const MONTH_SECONDS: f64 = 2_592_000.0;

fn local_ts(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> i64 {
    let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)
        .unwrap_or_else(|| chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap())
        .and_hms_opt(hour, min, sec)
        .unwrap();
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|| Local::now().timestamp())
}

pub fn range_start(range: &str) -> i64 {
    let now = Local::now();
    let today = local_ts(now.year(), now.month(), now.day(), 0, 0, 0);
    match range {
        "7d" => today - 6 * 86_400,
        "30d" => today - 29 * 86_400,
        "all" => 0,
        _ => today,
    }
}

fn shift_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    let total = year * 12 + (month as i32 - 1) + delta;
    (total.div_euclid(12), (total.rem_euclid(12) as u32) + 1)
}

fn month_bounds(year: i32, month: u32) -> (i64, i64) {
    let (ny, nm) = shift_month(year, month, 1);
    (
        local_ts(year, month, 1, 0, 0, 0),
        local_ts(ny, nm, 1, 0, 0, 0),
    )
}

fn empty_metrics() -> Value {
    json!({
        "requests": 0,
        "ok": 0,
        "input_tokens": 0,
        "output_tokens": 0,
        "tokens": 0,
        "new_input_tokens": 0,
        "cache_read_tokens": 0,
        "cache_create_tokens": 0,
        "reasoning_tokens": 0,
        "weighted_units": 0.0,
        "cost": 0.0,
    })
}

fn add_row_to_metrics(metrics: &mut Value, row: &Value) {
    let inc = |key: &str| row.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
    let obj = metrics.as_object_mut().unwrap();
    for key in [
        "requests",
        "ok",
        "input_tokens",
        "output_tokens",
        "tokens",
        "new_input_tokens",
        "cache_read_tokens",
        "cache_create_tokens",
        "reasoning_tokens",
    ] {
        let cur = obj.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        obj.insert(key.to_string(), json!((cur + inc(key)) as i64));
    }
    for key in ["weighted_units", "cost"] {
        let cur = obj.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0);
        obj.insert(key.to_string(), json!(cur + inc(key)));
    }
}

fn normalize_summary(raw: &Value) -> Value {
    let input = raw.get("input_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
    let output = raw.get("output_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
    let cache_read = raw.get("cache_read_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
    let cache_create = raw.get("cache_create_tokens").and_then(|v| v.as_i64()).unwrap_or(0);
    let requests = raw.get("requests").and_then(|v| v.as_i64()).unwrap_or(0);
    let ok = raw.get("ok").and_then(|v| v.as_i64()).unwrap_or(0);
    json!({
        "requests": requests,
        "ok": ok,
        "errors": raw.get("errors").and_then(|v| v.as_i64()).unwrap_or(0),
        "input_tokens": input,
        "new_input_tokens": raw.get("new_input_tokens").and_then(|v| v.as_i64()).unwrap_or(0),
        "output_tokens": output,
        "tokens": input + output,
        "cache_read_tokens": cache_read,
        "cache_create_tokens": cache_create,
        "reasoning_tokens": raw.get("reasoning_tokens").and_then(|v| v.as_i64()).unwrap_or(0),
        "cache_hit_rate": if input > 0 { cache_read as f64 / input as f64 } else { 0.0 },
        "weighted_units": raw.get("weighted_units").and_then(|v| v.as_f64()).unwrap_or(0.0),
        "cost": raw.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0),
        "avg_duration_ms": raw.get("avg_duration_ms").cloned().unwrap_or(json!(0.0)),
        "avg_ttft_ms": raw.get("avg_ttft_ms").cloned().unwrap_or(json!(0.0)),
    })
}

pub fn usage_payload(
    cfg: &Config,
    store: &Store,
    pool: &Pool,
    range: &str,
    provider: Option<&str>,
    model: Option<&str>,
    app: Option<&str>,
) -> Value {
    let now = Local::now();
    let today = local_ts(now.year(), now.month(), now.day(), 0, 0, 0);
    let range = match range {
        "7d" | "30d" | "all" => range,
        _ => "today",
    };
    let filter = LogFilter {
        start: None,
        provider: provider.map(|s| s.to_string()).filter(|s| !s.trim().is_empty()),
        model: model.map(|s| s.to_string()).filter(|s| !s.trim().is_empty()),
        app: app.map(|s| s.to_string()).filter(|s| !s.trim().is_empty()),
        ok: None,
    };

    // 停用的账号不进入展示（进度、图例、图例分组）；供应商页仍可管理。
    let role_snaps = pool.snapshot();
    let disabled_names: HashSet<String> = role_snaps
        .iter()
        .filter(|v| v.get("state").and_then(|s| s.as_str()) == Some("disabled"))
        .filter_map(|v| v.get("name").and_then(|s| s.as_str()).map(|s| s.to_string()))
        .collect();
    let active_providers: HashSet<String> = cfg
        .providers
        .values()
        .filter(|p| p.accounts.iter().any(|a| !disabled_names.contains(&a.name)))
        .map(|p| p.name.clone())
        .collect();
    let account_order: Vec<String> = cfg
        .providers
        .values()
        .flat_map(|p| p.accounts.iter().map(|a| a.name.clone()))
        .filter(|name| !disabled_names.contains(name))
        .collect();

    let start = match range {
        "7d" => today - 6 * 86_400,
        "30d" => today - 29 * 86_400,
        "all" => 0,
        _ => today,
    };
    let range_filter = LogFilter {
        start: Some(start),
        ..filter.clone()
    };
    let summary = normalize_summary(&store.stats_filtered(&range_filter));
    let breakdown_providers: Vec<Value> = store
        .usage_breakdown("provider", &range_filter)
        .into_iter()
        .filter(|r| {
            r.get("key")
                .and_then(|k| k.as_str())
                .map(|k| active_providers.contains(k) || crate::server::is_official_provider(k))
                .unwrap_or(false)
        })
        .collect();
    let breakdown_models = store.usage_breakdown("model", &range_filter);
    let breakdown_apps = store.usage_breakdown("app", &range_filter);

    let mut buckets: Vec<Value> = Vec::new();
    match range {
        "today" | "7d" | "30d" => {
            let (count, bucket_secs) = if range == "today" {
                (24usize, 3600i64)
            } else if range == "7d" {
                (7usize, 86_400i64)
            } else {
                (30usize, 86_400i64)
            };
            let bucket_start = if range == "today" { today } else { start };
            let rows = store.usage_by_bucket(bucket_start, bucket_secs, &filter);
            for i in 0..count {
                let ts = bucket_start + i as i64 * bucket_secs;
                let label = if range == "today" {
                    Local
                        .timestamp_opt(ts, 0)
                        .single()
                        .map(|dt| dt.format("%H:00").to_string())
                        .unwrap_or_default()
                } else {
                    Local
                        .timestamp_opt(ts, 0)
                        .single()
                        .map(|dt| dt.format("%m-%d").to_string())
                        .unwrap_or_default()
                };
                buckets.push(json!({
                    "label": label,
                    "ts": ts,
                    "total": empty_metrics(),
                    "accounts": {},
                }));
            }
            for row in &rows {
                let idx = row.get("bucket").and_then(|v| v.as_i64()).unwrap_or(-1);
                if idx < 0 || idx as usize >= count {
                    continue;
                }
                let acc = row.get("account").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if acc.is_empty() {
                    continue;
                }
                let b = &mut buckets[idx as usize];
                add_row_to_metrics(&mut b["total"], row);
                let entry = b["accounts"].as_object_mut().unwrap().entry(acc).or_insert_with(empty_metrics);
                add_row_to_metrics(entry, row);
            }
        }
        _ => {
            let rows = store.usage_by_month(&filter);
            let mut by_month: Map<String, Value> = Map::new();
            for row in &rows {
                let month = row.get("month").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if month.is_empty() {
                    continue;
                }
                let acc = row.get("account").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if acc.is_empty() {
                    continue;
                }
                let b = by_month.entry(month.clone()).or_insert_with(|| {
                    json!({"label": month, "ts": 0, "total": empty_metrics(), "accounts": {}})
                });
                add_row_to_metrics(&mut b["total"], row);
                let entry = b["accounts"].as_object_mut().unwrap().entry(acc).or_insert_with(empty_metrics);
                add_row_to_metrics(entry, row);
            }
            let current_month = now.format("%Y-%m").to_string();
            by_month
                .entry(current_month.clone())
                .or_insert_with(|| json!({"label": current_month, "ts": 0, "total": empty_metrics(), "accounts": {}}));
            let mut months: Vec<String> = by_month.keys().cloned().collect();
            months.sort();
            if months.len() > 12 {
                months = months.split_off(months.len() - 12);
            }
            for m in months {
                if let Some(v) = by_month.remove(&m) {
                    buckets.push(v);
                }
            }
        }
    }

    // ---------------- 月度进度（当前自然月） ----------------
    let (month_start, next_month_start) = month_bounds(now.year(), now.month());
    let month_rows = store.usage_by_month(&LogFilter::default());
    let month_key = now.format("%Y-%m").to_string();
    let quota_snapshots = pool.quota_snapshots();
    let account_snapshots: Map<String, Value> = pool
        .snapshot()
        .into_iter()
        .filter_map(|v| {
            let name = v.get("name").and_then(|n| n.as_str())?.to_string();
            Some((name, v))
        })
        .collect();

    let mut monthly_accounts: Vec<Value> = Vec::new();
    let mut total_used = 0.0f64;
    let mut total_capacity = 0.0f64;
    // 相同密钥共享同一份额度：容量只计一次，避免共享 Key 被重复算成多个池。
    let mut key_capacity: HashMap<String, (String, f64)> = HashMap::new();
    let mut counted_keys: HashSet<String> = HashSet::new();
    for name in &account_order {
        let Some((_, acc)) = cfg.find_account(name) else {
            continue;
        };
        let used_month = store.weighted_units_between(name, month_start, next_month_start);
        let token_month: i64 = month_rows
            .iter()
            .filter(|r| {
                r.get("month").and_then(|v| v.as_str()) == Some(month_key.as_str())
                    && r.get("account").and_then(|v| v.as_str()) == Some(name.as_str())
            })
            .filter_map(|r| r.get("tokens").and_then(|v| v.as_i64()))
            .sum();
        let snap = account_snapshots.get(name);
        let state = snap
            .and_then(|v| v.get("state").and_then(|s| s.as_str()))
            .unwrap_or("idle");
        let disabled = state == "disabled";
        let q = acc.quota.as_ref();
        let raw_key = acc.resolved_key.trim().to_string();
        let (capacity, progress, metered, zone, remaining_ratio, reset_in_seconds, shared_with) =
            match (q, quota_snapshots.get(name)) {
                (Some(_), Some(qs)) => {
                    let period = (qs.cycle_end - qs.cycle_start).max(1) as f64;
                    let own_cap = qs.limit_normalized * (MONTH_SECONDS / period);
                    let mut shared_with = None;
                    let capacity = if raw_key.is_empty() {
                        own_cap
                    } else if let Some((first, cap)) = key_capacity.get(&raw_key) {
                        shared_with = Some(first.clone());
                        *cap
                    } else {
                        key_capacity.insert(raw_key.clone(), (name.clone(), own_cap));
                        own_cap
                    };
                    let first_time = raw_key.is_empty() || counted_keys.insert(raw_key.clone());
                    if first_time && !disabled {
                        total_capacity += own_cap;
                    }
                    let prog = if capacity > 0.0 { used_month / capacity } else { 0.0 };
                    (
                        Some(capacity),
                        Some(prog),
                        true,
                        qs.zone.clone(),
                        qs.remaining_ratio,
                        qs.reset_in_seconds,
                        shared_with,
                    )
                }
                _ => (None, None, false, "free".to_string(), 0.0, 0, None),
            };
        if metered && !disabled {
            total_used += used_month;
        }
        monthly_accounts.push(json!({
            "name": name,
            "provider": cfg.find_account(name).map(|(p, _)| p.name.clone()).unwrap_or_default(),
            "metered": metered,
            "used_units": used_month,
            "capacity_units": capacity,
            "progress": progress,
            "tokens": token_month,
            "zone": zone,
            "remaining_ratio": remaining_ratio,
            "reset_in_seconds": reset_in_seconds,
            "state": state,
            "disabled": disabled,
            "shared_quota_with": shared_with,
        }));
    }

    // 最近 6 个月堆叠小图
    let mut month_trend: Vec<Value> = Vec::new();
    for back in (0..6).rev() {
        let (y, m) = shift_month(now.year(), now.month() as u32, -back);
        let key = format!("{y:04}-{m:02}");
        let mut total_units = 0.0f64;
        let mut total_cost = 0.0f64;
        let mut accounts = Map::new();
        for row in &month_rows {
            if row.get("month").and_then(|v| v.as_str()) != Some(key.as_str()) {
                continue;
            }
            let acc = row.get("account").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let units = row.get("weighted_units").and_then(|v| v.as_f64()).unwrap_or(0.0);
            total_units += units;
            total_cost += row.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let cur = accounts.get(&acc).and_then(|v| v.as_f64()).unwrap_or(0.0);
            accounts.insert(acc, json!(cur + units));
        }
        month_trend.push(json!({
            "month": key,
            "label": format!("{:02}月", m),
            "current": back == 0,
            "used_units": total_units,
            "cost": total_cost,
            "accounts": accounts,
        }));
    }

    let mut providers: Vec<String> = cfg
        .providers
        .values()
        .filter(|p| active_providers.contains(&p.name))
        .map(|p| p.name.clone())
        .collect();
    for official in breakdown_providers.iter().filter_map(|r| {
        r.get("key")
            .and_then(|k| k.as_str())
            .filter(|k| crate::server::is_official_provider(k))
    }) {
        if !providers.iter().any(|p| p == official) {
            providers.push(official.to_string());
        }
    }
    for fallback in [crate::server::OFFICIAL_PROVIDER, crate::server::CLAUDE_OFFICIAL_PROVIDER] {
        if !providers.iter().any(|p| p == fallback) {
            providers.push(fallback.to_string());
        }
    }
    // 模型筛选：选中应用或供应商时直接取最近一周日志里的模型路由（含官方模型）；
    // 日志暂无样本时回退到按供应商过滤的配置路由；未限定范围时配置路由 + 最近日志合并。
    let has_scope = provider.map(|s| !s.trim().is_empty()).unwrap_or(false)
        || app.map(|s| !s.trim().is_empty()).unwrap_or(false);
    let recent_models = store.recent_log_models(now_ts() - 7 * 86_400, app, provider, 200);
    let mut models: Vec<String> = if has_scope && !recent_models.is_empty() {
        recent_models
    } else {
        let mut base: Vec<String> = cfg
            .routes
            .iter()
            .filter(|(_, r)| match provider {
                Some(prov) if !prov.trim().is_empty() => {
                    r.targets.iter().any(|t| t.provider == prov.trim())
                }
                _ => r.targets.iter().any(|t| active_providers.contains(&t.provider)),
            })
            .map(|(alias, _)| alias.clone())
            .collect();
        for model in recent_models {
            if !base.iter().any(|m| m == &model) {
                base.push(model);
            }
        }
        base
    };
    models.dedup();
    let apps = store.distinct_apps();

    json!({
        "range": range,
        "range_start": start,
        "generated_at": now_ts(),
        "summary": summary,
        "accounts": account_order,
        "buckets": buckets,
        "breakdown": {
            "providers": breakdown_providers,
            "models": breakdown_models,
            "apps": breakdown_apps,
        },
        "filters": {
            "providers": providers,
            "models": models,
            "apps": apps,
        },
        "currency": cfg.pricing.currency,
        "currency_symbol": cfg.pricing.currency_symbol,
        "monthly": {
            "month": month_key,
            "used_units": total_used,
            "capacity_units": total_capacity,
            "progress": if total_capacity > 0.0 { total_used / total_capacity } else { 0.0 },
            "accounts": monthly_accounts,
            "trend": month_trend,
        },
    })
}
