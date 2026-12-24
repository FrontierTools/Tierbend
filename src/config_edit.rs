//! 面板触发的配置持久化编辑：只改目标字段，写前完整校验，写后热重载配置。

use std::collections::HashSet;
use std::fs;

use indexmap::IndexMap;
use serde::Deserialize;
use serde_yaml::Value as Yaml;

use crate::config::{load_with_text, Config, ConfigError, PricingRates};

#[derive(Debug, Clone, Deserialize, Default)]
pub struct RouteEdit {
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub upstream_model: String,
    #[serde(default)]
    pub priority: Option<i32>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AccountEdit {
    #[serde(default)]
    pub name: String,
    /// 输入新密钥才覆盖；None/空串保留旧密钥
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub max_concurrency: Option<usize>,
    #[serde(default)]
    pub weight: Option<f64>,
    /// auto | direct | proxy；空串=继承供应商
    #[serde(default)]
    pub proxy: Option<String>,
    /// None 或 <= 0 表示移除额度配置（免费/未计量）
    #[serde(default)]
    pub quota_limit: Option<f64>,
    #[serde(default)]
    pub quota_period_seconds: Option<i64>,
    #[serde(default)]
    pub quota_settle_seconds: Option<i64>,
    /// 额度周期锚点（RFC3339）；空串表示清除
    #[serde(default)]
    pub quota_reset_at: Option<String>,
    /// 模型倍率；传空对象表示清除
    #[serde(default)]
    pub quota_model_multipliers: Option<IndexMap<String, f64>>,
    #[serde(default)]
    pub quota_hard_floor: Option<f64>,
    #[serde(default)]
    pub rpm: Option<f64>,
    #[serde(default)]
    pub tpm: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProviderEdit {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub wire: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub usage_url: Option<String>,
    #[serde(default)]
    pub auth: Option<String>,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub max_tokens_param: Option<String>,
    /// 计费方式：plan（套餐）/ balance（余额）；空串表示按地址自动识别
    #[serde(default)]
    pub billing_mode: Option<String>,
    /// 预设 id（如 opencode-go）；动作同其他字段，空串表示清除
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub supports_reasoning_effort: Option<bool>,
    /// 上游原生思考强度档位；Some(空数组) 表示清除声明
    #[serde(default)]
    pub reasoning_effort_levels: Option<Vec<String>>,
    /// 无法匹配客户端档位时回退的默认思考强度；空字符串/None 表示清除
    #[serde(default)]
    pub default_reasoning_effort: Option<String>,
    #[serde(default)]
    pub input_includes_cache: Option<bool>,
    #[serde(default)]
    pub headers: Option<IndexMap<String, String>>,
    #[serde(default)]
    pub forward_headers: Option<Vec<String>>,
    #[serde(default)]
    pub accounts: Option<Vec<AccountEdit>>,
    #[serde(default)]
    pub routes: Vec<RouteEdit>,
    /// true：先移除该供应商在所有路由中的目标，再按 routes 重建（用于删除路由目标）
    #[serde(default)]
    pub replace_routes: bool,
    #[serde(default)]
    pub create_only: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AggregationEdit {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub providers: Vec<String>,
    /// 按供应商筛选账号；未出现该供应商键表示包含其全部账号。
    #[serde(default)]
    pub accounts: IndexMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ServerEdit {
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub client_key: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    /// 池级额度策略：剩余比例低于该值停止调度（0~1）
    #[serde(default)]
    pub quota_hard_floor: Option<f64>,
    /// 界面语言：auto / zh / en
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProxyEdit {
    pub mode: Option<String>,
    pub url: Option<String>,
    pub candidates: Option<Vec<String>>,
    pub ports: Option<Vec<u16>>,
    pub probe_url: Option<String>,
    pub failure_probe_debounce_seconds: Option<u64>,
    pub probe_timeout_seconds: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PricingRatesEdit {
    #[serde(default)]
    pub input_per_million: Option<f64>,
    #[serde(default)]
    pub output_per_million: Option<f64>,
    #[serde(default)]
    pub cache_read_per_million: Option<f64>,
    #[serde(default)]
    pub cache_create_per_million: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PricingEdit {
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub currency_symbol: Option<String>,
    #[serde(default)]
    pub default: Option<PricingRatesEdit>,
    #[serde(default)]
    pub models: Option<IndexMap<String, PricingRatesEdit>>,
    #[serde(default)]
    pub remove_models: Vec<String>,
}

fn key(k: &str) -> Yaml {
    Yaml::String(k.to_string())
}

fn ensure_mapping<'a>(parent: &'a mut serde_yaml::Mapping, name: &str) -> &'a mut serde_yaml::Mapping {
    let entry = parent
        .entry(key(name))
        .or_insert_with(|| Yaml::Mapping(serde_yaml::Mapping::new()));
    if !entry.is_mapping() {
        *entry = Yaml::Mapping(serde_yaml::Mapping::new());
    }
    entry.as_mapping_mut().unwrap()
}

fn set_str(map: &mut serde_yaml::Mapping, k: &str, v: &str) {
    map.insert(key(k), Yaml::String(v.to_string()));
}

fn read_doc(cfg: &Config) -> Result<Yaml, ConfigError> {
    let text = fs::read_to_string(&cfg.path)
        .map_err(|e| ConfigError::Message(format!("读取配置 {} 失败: {e}", cfg.path.display())))?;
    let mut doc: Yaml = serde_yaml::from_str(&text)
        .map_err(|e| ConfigError::Message(format!("YAML 解析失败: {e}")))?;
    if !doc.is_mapping() {
        return Err(ConfigError::Message("配置文件顶层必须是映射".into()));
    }
    let root = doc.as_mapping_mut().unwrap();
    if !root.contains_key(&key("providers")) {
        root.insert(key("providers"), Yaml::Sequence(Vec::new()));
    }
    Ok(doc)
}

fn write_doc_and_reload(cfg: &Config, doc: &Yaml) -> Result<Config, ConfigError> {
    let body = serde_yaml::to_string(doc)
        .map_err(|e| ConfigError::Message(format!("YAML 序列化失败: {e}")))?;
    let text = format!(
        "# 本文件由 Tierbend 面板保存改写；改写前原文（含注释）备份在同目录 .bak 文件\n{body}"
    );
    // 写前完整校验，校验失败不触碰磁盘
    let next = load_with_text(&cfg.path, &text)?;
    let file_name = cfg
        .path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "config.yaml".into());
    let backup = cfg.path.with_file_name(format!("{file_name}.bak"));
    if cfg.path.is_file() {
        fs::copy(&cfg.path, &backup)
            .map_err(|e| ConfigError::Message(format!("备份配置到 {} 失败: {e}", backup.display())))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&backup, fs::Permissions::from_mode(0o600));
        }
    }
    let tmp = cfg
        .path
        .with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
    fs::write(&tmp, text.as_bytes())
        .map_err(|e| ConfigError::Message(format!("写入临时配置 {} 失败: {e}", tmp.display())))?;
    if let Err(e) = fs::rename(&tmp, &cfg.path) {
        let _ = fs::remove_file(&tmp);
        return Err(ConfigError::Message(format!(
            "写入配置 {} 失败: {e}",
            cfg.path.display()
        )));
    }
    Ok(next)
}

fn parse_policy(raw: &str) -> Result<Option<Yaml>, String> {
    match raw.trim().to_lowercase().as_str() {
        "" => Ok(None),
        "auto" | "direct" | "proxy" => Ok(Some(Yaml::String(raw.trim().to_lowercase()))),
        other => Err(format!("proxy 只能是 auto/direct/proxy，收到 {other}")),
    }
}

fn apply_account_edit(
    old_accounts: &[Yaml],
    a: &AccountEdit,
    seen: &mut HashSet<String>,
    allow_keyless: bool,
) -> Result<Yaml, ConfigError> {
    let aname = a.name.trim();
    if aname.is_empty() {
        return Err(ConfigError::Message("账号名称不能为空".into()));
    }
    if !seen.insert(aname.to_string()) {
        return Err(ConfigError::Message(format!("账号名重复: {aname}")));
    }
    let old = old_accounts.iter().find(|v| {
        v.get("name").and_then(|x| x.as_str()).map(str::trim) == Some(aname)
    });
    let mut am: serde_yaml::Mapping = old
        .and_then(|v| v.as_mapping())
        .cloned()
        .unwrap_or_default();
    set_str(&mut am, "name", aname);

    match a.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => {
            set_str(&mut am, "api_key", k);
            am.remove(&key("api_key_env"));
        }
        None => {
            if let Some(env_name) = a.api_key_env.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                set_str(&mut am, "api_key_env", env_name);
            }
        }
    }
    let has_key_field = ["api_key", "api_key_env"].iter().any(|field| {
        am.get(&key(field))
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    });
    if !allow_keyless && !has_key_field {
        return Err(ConfigError::Message(format!(
            "账号 {aname} 未配置 API Key：聚合池仅支持 API Key 账号，不支持官方账号登录"
        )));
    }
    if let Some(c) = a.max_concurrency {
        am.insert(
            key("max_concurrency"),
            Yaml::Number((c.clamp(1, 6) as u64).into()),
        );
    }
    if let Some(w) = a.weight {
        if w.is_finite() && w > 0.0 {
            am.insert(key("weight"), serde_yaml::to_value(w).unwrap());
        }
    }
    if let Some(p) = a.proxy.as_deref() {
        match parse_policy(p).map_err(ConfigError::Message)? {
            Some(v) => {
                am.insert(key("proxy"), v);
            }
            None => {
                am.remove(&key("proxy"));
            }
        }
    }

    let has_quota_field_edit = a.quota_period_seconds.is_some()
        || a.quota_settle_seconds.is_some()
        || a.quota_reset_at.is_some()
        || a.quota_model_multipliers.is_some()
        || a.quota_hard_floor.is_some();
    let remove_quota = matches!(a.quota_limit, Some(limit) if !(limit.is_finite() && limit > 0.0));
    if remove_quota {
        am.remove(&key("quota"));
    } else if a.quota_limit.is_some()
        || (has_quota_field_edit && am.get(&key("quota")).and_then(|v| v.as_mapping()).is_some())
    {
        let mut qm: serde_yaml::Mapping = am
            .get(&key("quota"))
            .and_then(|v| v.as_mapping())
            .cloned()
            .unwrap_or_default();
        if let Some(limit) = a.quota_limit.filter(|l| l.is_finite() && *l > 0.0) {
            qm.insert(key("limit"), serde_yaml::to_value(limit).unwrap());
        }
        if qm.contains_key(&key("limit")) {
            let period = a
                .quota_period_seconds
                .filter(|p| *p > 0)
                .or_else(|| qm.get(&key("period_seconds")).and_then(|v| v.as_i64()))
                .unwrap_or(2_592_000);
            qm.insert(key("period_seconds"), Yaml::Number(period.into()));
            let settle = a
                .quota_settle_seconds
                .filter(|s| *s >= 0)
                .or_else(|| qm.get(&key("settle_seconds")).and_then(|v| v.as_i64()))
                .unwrap_or(30);
            qm.insert(key("settle_seconds"), Yaml::Number(settle.into()));
            if let Some(reset) = a.quota_reset_at.as_deref() {
                let reset = reset.trim();
                if reset.is_empty() {
                    qm.remove(&key("reset_at"));
                } else {
                    chrono::DateTime::parse_from_rfc3339(reset).map_err(|e| {
                        ConfigError::Message(format!(
                            "账号 {aname} 的 quota.reset_at 不是合法 RFC3339 时间: {e}"
                        ))
                    })?;
                    set_str(&mut qm, "reset_at", reset);
                }
            }
            if let Some(mult) = a.quota_model_multipliers.as_ref() {
                let mut mm = serde_yaml::Mapping::new();
                for (model, value) in mult {
                    let m = model.trim();
                    if m.is_empty() || !value.is_finite() || *value <= 0.0 {
                        return Err(ConfigError::Message(format!(
                            "账号 {aname} 的 quota.model_multipliers 项 {model} 非法"
                        )));
                    }
                    mm.insert(key(m), serde_yaml::to_value(value).unwrap());
                }
                if mm.is_empty() {
                    qm.remove(&key("model_multipliers"));
                } else {
                    qm.insert(key("model_multipliers"), Yaml::Mapping(mm));
                }
            }
            if let Some(v) = a.quota_hard_floor {
                if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                    return Err(ConfigError::Message(format!(
                        "账号 {aname} 的 quota.hard_floor 必须在 0~1 之间"
                    )));
                }
                qm.insert(key("hard_floor"), serde_yaml::to_value(v).unwrap());
            }
            am.insert(key("quota"), Yaml::Mapping(qm));
        }
    }

    if a.rpm.is_some() || a.tpm.is_some() {
        let mut rm: serde_yaml::Mapping = am
            .get(&key("rate_limit"))
            .and_then(|v| v.as_mapping())
            .cloned()
            .unwrap_or_default();
        if let Some(v) = a.rpm {
            if v.is_finite() && v > 0.0 {
                rm.insert(key("rpm"), serde_yaml::to_value(v).unwrap());
            } else {
                rm.remove(&key("rpm"));
            }
        }
        if let Some(v) = a.tpm {
            if v.is_finite() && v > 0.0 {
                rm.insert(key("tpm"), serde_yaml::to_value(v).unwrap());
            } else {
                rm.remove(&key("tpm"));
            }
        }
        if rm.is_empty() {
            am.remove(&key("rate_limit"));
        } else {
            am.insert(key("rate_limit"), Yaml::Mapping(rm));
        }
    }
    Ok(Yaml::Mapping(am))
}

fn next_unique_account_name(base: &str, used: &HashSet<String>) -> String {
    let base = base.trim();
    if !used.contains(base) {
        return base.to_string();
    }
    let mut digits_start = base.len();
    for (i, ch) in base.char_indices().rev() {
        if ch.is_ascii_digit() {
            digits_start = i;
        } else {
            break;
        }
    }
    let (stem, mut n) = if digits_start < base.len() && digits_start > 0 {
        let sep = base[..digits_start].chars().last().unwrap_or('-');
        if sep == '-' || sep == '_' {
            let num = base[digits_start..].parse::<u64>().unwrap_or(0);
            (&base[..digits_start], num.max(1) + 1)
        } else {
            (base, 2)
        }
    } else {
        (base, 2)
    };
    let join = |stem: &str, n: u64| {
        if stem.ends_with('-') || stem.ends_with('_') {
            format!("{stem}{n}")
        } else {
            format!("{stem}-{n}")
        }
    };
    loop {
        let candidate = join(stem, n);
        if !used.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn collect_account_names(providers: &[Yaml]) -> HashSet<String> {
    let mut names = HashSet::new();
    for p in providers {
        if let Some(accounts) = p.get("accounts").and_then(|v| v.as_sequence()) {
            for a in accounts {
                if let Some(name) = a.get("name").and_then(|v| v.as_str()) {
                    let name = name.trim();
                    if !name.is_empty() {
                        names.insert(name.to_string());
                    }
                }
            }
        }
    }
    names
}

pub fn save_provider(cfg: &Config, edit: &ProviderEdit) -> Result<Config, ConfigError> {
    let name = edit.name.trim();
    if name.is_empty() {
        return Err(ConfigError::Message("供应商名称不能为空".into()));
    }
    let mut doc = read_doc(cfg)?;
    let root = doc.as_mapping_mut().unwrap();
    let providers = root
        .get_mut(&key("providers"))
        .and_then(|v| v.as_sequence_mut())
        .ok_or_else(|| ConfigError::Message("providers 必须是列表".into()))?;

    let existing_idx = providers.iter().position(|p| {
        p.get("name").and_then(|v| v.as_str()).map(str::trim) == Some(name)
    });
    // 新增供应商时若同名供应商已存在：不覆盖现有配置，而是把本次账号追加进去；
    // 账号名与已有账号冲突时按顺序递增（如 Go-1 → Go-2）。
    if edit.create_only {
        if let Some(idx) = existing_idx {
            let accounts_in = edit.accounts.as_ref().ok_or_else(|| {
                ConfigError::Message("新供应商至少需要一个账号".into())
            })?;
            if accounts_in.is_empty() {
                return Err(ConfigError::Message("新供应商至少需要一个账号".into()));
            }
            let old_provider = providers[idx].clone();
            let mut pm = old_provider
                .as_mapping()
                .cloned()
                .unwrap_or_default();
            let mut existing_accounts: Vec<Yaml> = pm
                .get(&key("accounts"))
                .and_then(|v| v.as_sequence())
                .cloned()
                .unwrap_or_default();
            let existing_auth = pm
                .get(&key("auth"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_else(|| "bearer".to_string());
            let allow_keyless = existing_auth == "none";
            // 再次添加同一供应商时保留原有配置；仅补齐此前缺失的计费方式/预设标记。
            if !pm.contains_key(&key("billing_mode")) {
                if let Some(m) = edit.billing_mode.as_deref() {
                    match m.trim().to_ascii_lowercase().as_str() {
                        "plan" | "subscription" | "套餐" => set_str(&mut pm, "billing_mode", "plan"),
                        "balance" | "payg" | "pay-as-you-go" | "余额" => {
                            set_str(&mut pm, "billing_mode", "balance")
                        }
                        _ => {}
                    }
                }
            }
            if !pm.contains_key(&key("preset")) {
                if let Some(p) = edit.preset.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                    set_str(&mut pm, "preset", p);
                }
            }
            let mut used_names = collect_account_names(providers);
            let old_accounts_for_apply = existing_accounts.clone();
            let mut seen = HashSet::new();
            for a in accounts_in {
                let base = if a.name.trim().is_empty() {
                    format!("{name}-{}", existing_accounts.len() + 1)
                } else {
                    a.name.trim().to_string()
                };
                let unique = next_unique_account_name(&base, &used_names);
                let mut a2 = a.clone();
                a2.name = unique.clone();
                let yaml = apply_account_edit(&old_accounts_for_apply, &a2, &mut seen, allow_keyless)?;
                existing_accounts.push(yaml);
                used_names.insert(unique);
            }
            pm.insert(key("accounts"), Yaml::Sequence(existing_accounts));
            providers[idx] = Yaml::Mapping(pm);
            return write_doc_and_reload(cfg, &doc);
        }
    }
    let old_provider = existing_idx.map(|i| providers[i].clone());
    let mut pm: serde_yaml::Mapping = old_provider
        .as_ref()
        .and_then(|v| v.as_mapping())
        .cloned()
        .unwrap_or_default();
    set_str(&mut pm, "name", name);

    if let Some(w) = edit.wire.as_deref() {
        let w = w.trim().to_lowercase();
        if !matches!(w.as_str(), "responses" | "chat") {
            return Err(ConfigError::Message("wire 只能是 responses 或 chat".into()));
        }
        set_str(&mut pm, "wire", &w);
    } else if !pm.contains_key(&key("wire")) {
        set_str(&mut pm, "wire", "responses");
    }
    if let Some(u) = edit.base_url.as_deref() {
        let u = u.trim().trim_end_matches('/');
        if u.is_empty() {
            return Err(ConfigError::Message("base_url 不能为空".into()));
        }
        set_str(&mut pm, "base_url", u);
    } else if !pm.contains_key(&key("base_url")) {
        return Err(ConfigError::Message("base_url 不能为空".into()));
    }
    if let Some(u) = edit.usage_url.as_deref() {
        let u = u.trim().trim_end_matches('/');
        if u.is_empty() {
            pm.remove(&key("usage_url"));
        } else {
            crate::config::validate_usage_url(u).map_err(ConfigError::Message)?;
            set_str(&mut pm, "usage_url", u);
        }
    }
    if let Some(a) = edit.auth.as_deref() {
        let a = a.trim().to_lowercase();
        if !matches!(a.as_str(), "bearer" | "x-api-key" | "none") {
            return Err(ConfigError::Message("auth 只能是 bearer/x-api-key/none".into()));
        }
        set_str(&mut pm, "auth", &a);
    }
    if let Some(p) = edit.proxy.as_deref() {
        match parse_policy(p).map_err(ConfigError::Message)? {
            Some(v) => {
                pm.insert(key("proxy"), v);
            }
            None => {
                pm.remove(&key("proxy"));
            }
        }
    }
    if let Some(m) = edit.max_tokens_param.as_deref() {
        let m = m.trim();
        if m.is_empty() {
            pm.remove(&key("max_tokens_param"));
        } else {
            set_str(&mut pm, "max_tokens_param", m);
        }
    }
    if let Some(m) = edit.billing_mode.as_deref() {
        let normalized = m.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "" => {
                pm.remove(&key("billing_mode"));
            }
            "plan" | "subscription" | "套餐" => {
                set_str(&mut pm, "billing_mode", "plan");
            }
            "balance" | "payg" | "pay-as-you-go" | "余额" => {
                set_str(&mut pm, "billing_mode", "balance");
            }
            other => {
                return Err(ConfigError::Message(format!(
                    "billing_mode 只能是 plan/balance（套餐/余额），收到 {other}"
                )))
            }
        }
    }
    if let Some(p) = edit.preset.as_deref() {
        let p = p.trim();
        if p.is_empty() {
            pm.remove(&key("preset"));
        } else {
            set_str(&mut pm, "preset", p);
        }
    }
    if let Some(s) = edit.supports_reasoning_effort {
        pm.insert(key("supports_reasoning_effort"), Yaml::Bool(s));
    }
    if let Some(levels) = edit.reasoning_effort_levels.as_ref() {
        let raw: Vec<String> = levels.iter().map(|s| s.trim().to_string()).collect();
        for level in raw.iter().filter(|s| !s.is_empty()) {
            if crate::config::canonical_reasoning_effort(level).is_none() {
                return Err(ConfigError::Message(format!(
                    "reasoning_effort_levels 含未知档位: {level}（可选 none/minimal/low/medium/high/xhigh/max/ultra）"
                )));
            }
        }
        let normalized = crate::config::normalize_reasoning_effort_levels(&raw);
        if normalized.is_empty() {
            pm.remove(&key("reasoning_effort_levels"));
        } else {
            pm.insert(
                key("reasoning_effort_levels"),
                Yaml::Sequence(normalized.into_iter().map(Yaml::String).collect()),
            );
        }
    }
    if let Some(d) = edit.default_reasoning_effort.as_deref() {
        let d = d.trim().to_ascii_lowercase();
        if d.is_empty() {
            pm.remove(&key("default_reasoning_effort"));
        } else if let Some(canonical) = crate::config::canonical_reasoning_effort(&d) {
            set_str(&mut pm, "default_reasoning_effort", canonical);
        } else {
            return Err(ConfigError::Message(format!(
                "default_reasoning_effort 含未知档位: {d}（可选 none/minimal/low/medium/high/xhigh/max/ultra）"
            )));
        }
    }
    if let Some(v) = edit.input_includes_cache {
        pm.insert(key("input_includes_cache"), Yaml::Bool(v));
    }
    if let Some(h) = edit.headers.as_ref() {
        let mut hm = serde_yaml::Mapping::new();
        for (k, v) in h {
            hm.insert(key(k), Yaml::String(v.clone()));
        }
        if hm.is_empty() {
            pm.remove(&key("headers"));
        } else {
            pm.insert(key("headers"), Yaml::Mapping(hm));
        }
    }
    if let Some(fh) = edit.forward_headers.as_ref() {
        if fh.is_empty() {
            pm.remove(&key("forward_headers"));
        } else {
            pm.insert(
                key("forward_headers"),
                Yaml::Sequence(fh.iter().map(|s| Yaml::String(s.clone())).collect()),
            );
        }
    }

    let effective_auth = edit
        .auth
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .or_else(|| {
            pm.get(&key("auth"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_lowercase())
        })
        .unwrap_or_else(|| "bearer".to_string());
    let allow_keyless = effective_auth == "none";

    match edit.accounts.as_ref() {
        Some(accounts) => {
            let old_accounts: Vec<Yaml> = old_provider
                .as_ref()
                .and_then(|v| v.get("accounts"))
                .and_then(|v| v.as_sequence())
                .cloned()
                .unwrap_or_default();
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            for a in accounts {
                out.push(apply_account_edit(&old_accounts, a, &mut seen, allow_keyless)?);
            }
            if out.is_empty() {
                return Err(ConfigError::Message("供应商至少需要一个账号".into()));
            }
            pm.insert(key("accounts"), Yaml::Sequence(out));
        }
        None => {
            if !pm.contains_key(&key("accounts")) {
                return Err(ConfigError::Message("新供应商至少需要一个账号".into()));
            }
        }
    }

    match existing_idx {
        Some(i) => providers[i] = Yaml::Mapping(pm),
        None => providers.push(Yaml::Mapping(pm)),
    }
    let provider_account_names: Vec<String> = providers
        .iter()
        .find(|p| p.get("name").and_then(|v| v.as_str()).map(str::trim) == Some(name))
        .and_then(|p| p.get("accounts"))
        .and_then(|v| v.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|a| a.get("name").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    // 供应商账号被删除/改名后，同步清理聚合中的账号筛选，避免保存后配置校验失败。
    if let Some(aggs) = root.get_mut(&key("aggregations")).and_then(|v| v.as_mapping_mut()) {
        for (_agg_id, agg) in aggs.iter_mut() {
            let Some(entry) = agg.as_mapping_mut() else {
                continue;
            };
            let Some(acct_map) = entry.get_mut(&key("accounts")).and_then(|v| v.as_mapping_mut()) else {
                continue;
            };
            let Some(list) = acct_map.get(&key(name)).and_then(|v| v.as_sequence()).cloned() else {
                continue;
            };
            let mut kept: Vec<Yaml> = list
                .into_iter()
                .filter(|v| {
                    v.as_str()
                        .map(|s| provider_account_names.iter().any(|x| x == s))
                        .unwrap_or(false)
                })
                .collect();
            if kept.is_empty() || kept.len() == provider_account_names.len() {
                acct_map.remove(&key(name));
            } else {
                acct_map.insert(key(name), Yaml::Sequence(std::mem::take(&mut kept)));
            }
        }
    }

    for r in &edit.routes {
        let alias = r.alias.trim();
        let upstream = r.upstream_model.trim();
        if alias.is_empty() || upstream.is_empty() {
            return Err(ConfigError::Message(
                "路由格式错误：每行必须是 `别名 = 上游模型`，可加 `, priority=2`".into(),
            ));
        }
        if let Some(priority) = r.priority {
            if priority < 0 {
                return Err(ConfigError::Message(format!(
                    "路由 {alias} 的 priority 不能为负数"
                )));
            }
        }
    }
    if edit.replace_routes {
        if let Some(routes) = root.get_mut(&key("routes")).and_then(|v| v.as_mapping_mut()) {
            let aliases: Vec<Yaml> = routes.keys().cloned().collect();
            for alias in aliases {
                let empty = match routes.get_mut(&alias).and_then(|v| v.as_sequence_mut()) {
                    Some(seq) => {
                        seq.retain(|t| t.get("provider").and_then(|v| v.as_str()) != Some(name));
                        seq.is_empty()
                    }
                    None => false,
                };
                if empty {
                    routes.remove(&alias);
                }
            }
        }
    }
    if !edit.routes.is_empty() {
        let routes = ensure_mapping(root, "routes");
        for r in &edit.routes {
            let alias = r.alias.trim();
            let upstream = r.upstream_model.trim();
            let entry = routes
                .entry(key(alias))
                .or_insert_with(|| Yaml::Sequence(Vec::new()));
            if !entry.is_sequence() {
                *entry = Yaml::Sequence(Vec::new());
            }
            let targets = entry.as_sequence_mut().unwrap();
            targets.retain(|t| t.get("provider").and_then(|v| v.as_str()) != Some(name));
            let mut tm = serde_yaml::Mapping::new();
            set_str(&mut tm, "provider", name);
            set_str(&mut tm, "upstream_model", upstream);
            tm.insert(key("priority"), Yaml::Number((r.priority.unwrap_or(1) as u64).into()));
            targets.push(Yaml::Mapping(tm));
        }
    }
    write_doc_and_reload(cfg, &doc)
}

fn valid_aggregation_id(id: &str) -> bool {
    !id.is_empty()
        && !id.eq_ignore_ascii_case("all")
        && id.len() <= 48
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn slugify_aggregation(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in name.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    let slug = out.trim_matches('-').chars().take(36).collect::<String>();
    if slug.is_empty() {
        format!("agg-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
    } else {
        slug
    }
}

pub fn save_aggregation(
    cfg: &Config,
    id: Option<&str>,
    edit: &AggregationEdit,
) -> Result<(Config, String), ConfigError> {
    let name = edit.name.trim();
    if name.is_empty() {
        return Err(ConfigError::Message("聚合名称不能为空".into()));
    }
    let mut providers: Vec<String> = Vec::new();
    for raw in &edit.providers {
        let p = raw.trim().to_string();
        if p.is_empty() || providers.iter().any(|x| x == &p) {
            continue;
        }
        if !cfg.providers.contains_key(&p) {
            return Err(ConfigError::Message(format!("供应商不存在: {p}")));
        }
        providers.push(p);
    }
    if providers.is_empty() {
        return Err(ConfigError::Message("聚合至少需要选择一个供应商".into()));
    }
    let selected: HashSet<&str> = providers.iter().map(String::as_str).collect();
    let mut accounts_map: serde_yaml::Mapping = serde_yaml::Mapping::new();
    for (raw_provider, raw_names) in &edit.accounts {
        let pname = raw_provider.trim();
        if pname.is_empty() {
            continue;
        }
        if !selected.contains(pname) {
            return Err(ConfigError::Message(format!(
                "accounts 引用了未选中的供应商: {pname}"
            )));
        }
        let provider = cfg
            .providers
            .get(pname)
            .ok_or_else(|| ConfigError::Message(format!("供应商不存在: {pname}")))?;
        let mut names: Vec<String> = Vec::new();
        for raw in raw_names {
            let aname = raw.trim().to_string();
            if aname.is_empty() || names.iter().any(|x| x == &aname) {
                continue;
            }
            if !provider.accounts.iter().any(|a| a.name == aname) {
                return Err(ConfigError::Message(format!(
                    "供应商 {pname} 下不存在账号: {aname}"
                )));
            }
            names.push(aname);
        }
        if names.is_empty() {
            return Err(ConfigError::Message(format!(
                "供应商 {pname} 至少需要选择一个账号；如不包含该供应商请取消勾选"
            )));
        }
        if names.len() == provider.accounts.len() {
            continue;
        }
        accounts_map.insert(
            key(pname),
            Yaml::Sequence(names.into_iter().map(Yaml::String).collect()),
        );
    }
    let mut doc = read_doc(cfg)?;
    let root = doc.as_mapping_mut().unwrap();
    let existing_ids: Vec<String> = root
        .get(&key("aggregations"))
        .and_then(|v| v.as_mapping())
        .map(|m| {
            m.keys()
                .filter_map(|k| k.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let chosen = match id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            if !valid_aggregation_id(raw) {
                return Err(ConfigError::Message(format!(
                    "聚合 id 不合法: {raw}（仅支持字母、数字、下划线、连字符，且不能为 all）"
                )));
            }
            let raw = raw.to_string();
            if !existing_ids.iter().any(|x| x == &raw) {
                return Err(ConfigError::Message(format!("聚合不存在: {raw}")));
            }
            raw
        }
        None => {
            let base = slugify_aggregation(name);
            let mut candidate = base.clone();
            let mut n = 2;
            while existing_ids.iter().any(|x| x == &candidate) || candidate.eq_ignore_ascii_case("all") {
                candidate = format!("{base}-{n}");
                n += 1;
            }
            candidate
        }
    };
    let aggregations = ensure_mapping(root, "aggregations");
    let mut entry = serde_yaml::Mapping::new();
    entry.insert(key("name"), Yaml::String(name.to_string()));
    entry.insert(
        key("providers"),
        Yaml::Sequence(providers.into_iter().map(Yaml::String).collect()),
    );
    if !accounts_map.is_empty() {
        entry.insert(key("accounts"), Yaml::Mapping(accounts_map));
    }
    if let Some(display_name) = cfg
        .aggregations
        .get(&chosen)
        .and_then(|a| a.default_model_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        set_str(&mut entry, "default_model_name", display_name);
    }
    aggregations.insert(key(&chosen), Yaml::Mapping(entry));
    let next = write_doc_and_reload(cfg, &doc)?;
    Ok((next, chosen))
}

/// 修改聚合默认模型的对外名称（默认聚合存到 server.default_model_name，自定义聚合存到该聚合配置）。
pub fn save_aggregation_default_name(
    cfg: &Config,
    id: &str,
    name: &str,
) -> Result<Config, ConfigError> {
    let id = id.trim();
    let name = name.trim();
    if name.is_empty() {
        return Err(ConfigError::Message("默认聚合模型名称不能为空".into()));
    }
    if name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ConfigError::Message("默认聚合模型名称不能包含空白或控制字符".into()));
    }
    if name.chars().count() > 64 {
        return Err(ConfigError::Message("默认聚合模型名称不能超过 64 个字符".into()));
    }
    let is_default = Config::is_default_aggregation(id);
    if !is_default && !cfg.aggregations.contains_key(id) {
        return Err(ConfigError::Message(format!("聚合不存在: {id}")));
    }
    let scope = if is_default { None } else { Some(id) };
    let actual = cfg
        .aggregation_default_model(scope)
        .ok_or_else(|| ConfigError::Message("该聚合没有可用的默认模型".into()))?;
    if cfg
        .aggregation_models(scope)
        .iter()
        .any(|m| m != &actual && m == name)
    {
        return Err(ConfigError::Message(format!(
            "名称 {name} 已被该聚合内的其他路由模型占用"
        )));
    }
    let mut doc = read_doc(cfg)?;
    let root = doc.as_mapping_mut().unwrap();
    if is_default {
        let server = ensure_mapping(root, "server");
        set_str(server, "default_model_name", name);
    } else {
        let entry = root
            .get_mut(&key("aggregations"))
            .and_then(|v| v.as_mapping_mut())
            .and_then(|aggs| aggs.get_mut(&key(id)))
            .and_then(|v| v.as_mapping_mut())
            .ok_or_else(|| ConfigError::Message(format!("聚合不存在: {id}")))?;
        set_str(entry, "default_model_name", name);
    }
    write_doc_and_reload(cfg, &doc)
}

pub fn delete_aggregation(cfg: &Config, id: &str) -> Result<Config, ConfigError> {
    let id = id.trim();
    if !valid_aggregation_id(id) {
        return Err(ConfigError::Message("默认聚合不能删除或聚合 id 不合法".into()));
    }
    let mut doc = read_doc(cfg)?;
    let root = doc.as_mapping_mut().unwrap();
    let Some(aggs) = root.get_mut(&key("aggregations")).and_then(|v| v.as_mapping_mut()) else {
        return Err(ConfigError::Message(format!("聚合不存在: {id}")));
    };
    if aggs.remove(&key(id)).is_none() {
        return Err(ConfigError::Message(format!("聚合不存在: {id}")));
    }
    if aggs.is_empty() {
        root.remove(&key("aggregations"));
    }
    write_doc_and_reload(cfg, &doc)
}

pub fn delete_provider(cfg: &Config, name: &str) -> Result<Config, ConfigError> {
    let mut doc = read_doc(cfg)?;
    let root = doc.as_mapping_mut().unwrap();
    {
        let providers = root
            .get_mut(&key("providers"))
            .and_then(|v| v.as_sequence_mut())
            .ok_or_else(|| ConfigError::Message("providers 必须是列表".into()))?;
        let before = providers.len();
        providers.retain(|p| p.get("name").and_then(|v| v.as_str()).map(str::trim) != Some(name));
        if providers.len() == before {
            return Err(ConfigError::Message(format!("未找到供应商: {name}")));
        }
    }
    // 聚合里也移除该供应商；聚合因此变空则整个删除。
    if let Some(aggs) = root.get_mut(&key("aggregations")).and_then(|v| v.as_mapping_mut()) {
        let agg_ids: Vec<Yaml> = aggs.keys().cloned().collect();
        for agg_id in agg_ids {
            if let Some(acct_map) = aggs
                .get_mut(&agg_id)
                .and_then(|v| v.as_mapping_mut())
                .and_then(|entry| entry.get_mut(&key("accounts")))
                .and_then(|v| v.as_mapping_mut())
            {
                acct_map.remove(&key(name));
            }
            let empty = match aggs.get_mut(&agg_id).and_then(|v| v.as_mapping_mut()) {
                Some(entry) => match entry.get_mut(&key("providers")).and_then(|v| v.as_sequence_mut()) {
                    Some(seq) => {
                        seq.retain(|p| p.as_str() != Some(name));
                        seq.is_empty()
                    }
                    None => false,
                },
                None => false,
            };
            if empty {
                aggs.remove(&agg_id);
            }
        }
        if aggs.is_empty() {
            root.remove(&key("aggregations"));
        }
    }
    // 同步清理路由中对被删供应商的引用；空路由移除。若删完后没有路由则拒绝。
    if let Some(routes) = root.get_mut(&key("routes")).and_then(|v| v.as_mapping_mut()) {
        let aliases: Vec<Yaml> = routes.keys().cloned().collect();
        for alias in aliases {
            let empty = match routes.get_mut(&alias).and_then(|v| v.as_sequence_mut()) {
                Some(seq) => {
                    seq.retain(|t| t.get("provider").and_then(|v| v.as_str()) != Some(name));
                    seq.is_empty()
                }
                None => false,
            };
            if empty {
                routes.remove(&alias);
            }
        }
        if routes.is_empty() {
            return Err(ConfigError::Message(format!(
                "不能删除供应商 {name}：它承载了全部路由，删除后池子将没有可用模型"
            )));
        }
    }
    write_doc_and_reload(cfg, &doc)
}

/// 保存接口/本地监听配置（host/port/client_key/default_model）。
pub fn save_server_settings(cfg: &Config, edit: &ServerEdit) -> Result<Config, ConfigError> {
    let mut doc = read_doc(cfg)?;
    let root = doc.as_mapping_mut().unwrap();
    let server = ensure_mapping(root, "server");
    if let Some(host) = edit.host.as_deref() {
        let h = host.trim();
        if h.is_empty() || h.chars().any(|c| c.is_whitespace()) {
            return Err(ConfigError::Message("监听地址不能为空且不能包含空白字符".into()));
        }
        set_str(server, "host", h);
    }
    if let Some(port) = edit.port {
        if port == 0 {
            return Err(ConfigError::Message("端口必须在 1~65535 之间".into()));
        }
        server.insert(key("port"), Yaml::Number((port as u64).into()));
    }
    if let Some(key_raw) = edit.client_key.as_deref() {
        let k = key_raw.trim();
        if k.is_empty() {
            return Err(ConfigError::Message("客户端 API Key 不能为空".into()));
        }
        if k.chars().any(|c| c.is_whitespace()) {
            return Err(ConfigError::Message("客户端 API Key 不能包含空白字符".into()));
        }
        server.insert(
            key("client_keys"),
            Yaml::Sequence(vec![Yaml::String(k.to_string())]),
        );
    }
    if let Some(dm) = edit.default_model.as_deref() {
        let dm = dm.trim();
        if dm.is_empty() {
            server.remove(&key("default_model"));
        } else {
            if !cfg.routes.contains_key(dm) {
                return Err(ConfigError::Message(format!(
                    "默认模型引用了未配置的路由: {dm}"
                )));
            }
            set_str(server, "default_model", dm);
        }
    }
    if let Some(lang) = edit.language.as_deref() {
        let norm = crate::i18n::normalize_setting(lang);
        set_str(server, "language", &norm);
    }
    if let Some(v) = edit.quota_hard_floor {
        if !v.is_finite() || !(0.0..=1.0).contains(&v) {
            return Err(ConfigError::Message("pool.quota.hard_floor 必须在 0~1 之间".into()));
        }
        let pool = ensure_mapping(root, "pool");
        let quota = ensure_mapping(pool, "quota");
        quota.insert(key("hard_floor"), serde_yaml::to_value(v).unwrap());
    }
    write_doc_and_reload(cfg, &doc)
}

pub fn save_proxy_settings(cfg: &Config, edit: &ProxyEdit) -> Result<Config, ConfigError> {
    let mut doc = read_doc(cfg)?;
    let root = doc.as_mapping_mut().unwrap();
    let network = ensure_mapping(root, "network");
    let proxy = ensure_mapping(network, "proxy");
    if let Some(mode) = edit.mode.as_deref() {
        let mode = mode.trim().to_lowercase();
        if !matches!(mode.as_str(), "auto" | "manual" | "off") {
            return Err(ConfigError::Message("network.proxy.mode 只能是 auto/manual/off".into()));
        }
        set_str(proxy, "mode", &mode);
    }
    if let Some(url) = edit.url.as_deref() {
        let url = url.trim();
        if url.is_empty() {
            proxy.insert(key("url"), Yaml::Null);
        } else {
            set_str(proxy, "url", url);
        }
    }
    if let Some(c) = edit.candidates.as_ref() {
        proxy.insert(
            key("candidates"),
            Yaml::Sequence(
                c.iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| Yaml::String(s.to_string()))
                    .collect(),
            ),
        );
    }
    if let Some(ports) = edit.ports.as_ref() {
        proxy.insert(
            key("ports"),
            Yaml::Sequence(
                ports
                    .iter()
                    .map(|p| Yaml::Number((*p as u64).into()))
                    .collect(),
            ),
        );
    }
    if let Some(u) = edit.probe_url.as_deref() {
        let u = u.trim();
        if u.is_empty() {
            proxy.insert(key("probe_url"), Yaml::Null);
        } else if !(u.starts_with("http://") || u.starts_with("https://")) {
            return Err(ConfigError::Message("探测地址必须以 http:// 或 https:// 开头".into()));
        } else {
            set_str(proxy, "probe_url", u);
        }
    }
    if let Some(t) = edit.failure_probe_debounce_seconds {
        proxy.insert(
            key("failure_probe_debounce_seconds"),
            Yaml::Number((t as u64).into()),
        );
    }
    if let Some(t) = edit.probe_timeout_seconds {
        if !t.is_finite() || t <= 0.0 {
            return Err(ConfigError::Message("探测超时必须大于 0".into()));
        }
        proxy.insert(key("probe_timeout_seconds"), serde_yaml::to_value(t).unwrap());
    }
    write_doc_and_reload(cfg, &doc)
}

fn merge_pricing_rates(body: &PricingRates, edit: &PricingRatesEdit) -> Result<Yaml, String> {
    let input = edit.input_per_million.unwrap_or(body.input_per_million);
    let output = edit.output_per_million.unwrap_or(body.output_per_million);
    let cache_read = edit.cache_read_per_million.unwrap_or(body.cache_read_per_million);
    let cache_create = edit.cache_create_per_million.unwrap_or(body.cache_create_per_million);
    for (name, value) in [
        ("input_per_million", input),
        ("output_per_million", output),
        ("cache_read_per_million", cache_read),
        ("cache_create_per_million", cache_create),
    ] {
        if !value.is_finite() || value < 0.0 || value > 1e9 {
            return Err(format!("单价 {name} 必须是 0~1e9 之间的有限数"));
        }
    }
    let mut m = serde_yaml::Mapping::new();
    m.insert(key("input_per_million"), serde_yaml::to_value(input).unwrap());
    m.insert(key("output_per_million"), serde_yaml::to_value(output).unwrap());
    m.insert(key("cache_read_per_million"), serde_yaml::to_value(cache_read).unwrap());
    m.insert(key("cache_create_per_million"), serde_yaml::to_value(cache_create).unwrap());
    Ok(Yaml::Mapping(m))
}

/// 保存本地计价配置（本地估算口径）；序列化、校验、备份、原子替换与热重载同其它配置编辑。
pub fn save_pricing(cfg: &Config, edit: &PricingEdit) -> Result<Config, ConfigError> {
    let mut doc = read_doc(cfg)?;
    let root = doc.as_mapping_mut().unwrap();
    let pricing = ensure_mapping(root, "pricing");
    if let Some(unit) = edit.unit.as_deref() {
        let u = unit.trim();
        if !u.is_empty() {
            set_str(pricing, "unit", u);
        }
    }
    if let Some(currency) = edit.currency.as_deref() {
        let c = currency.trim();
        if !c.is_empty() {
            set_str(pricing, "currency", c);
        }
    }
    if let Some(symbol) = edit.currency_symbol.as_deref() {
        set_str(pricing, "currency_symbol", symbol.trim());
    }
    let base_default = cfg.pricing.default.clone();
    if let Some(def) = edit.default.as_ref() {
        let y = merge_pricing_rates(&base_default, def).map_err(ConfigError::Message)?;
        pricing.insert(key("default"), y);
    }
    let mut models_map: serde_yaml::Mapping = pricing
        .get(&key("models"))
        .and_then(|v| v.as_mapping())
        .cloned()
        .unwrap_or_default();
    for rm in &edit.remove_models {
        let r = rm.trim();
        if !r.is_empty() {
            models_map.remove(&key(r));
        }
    }
    if let Some(models) = edit.models.as_ref() {
        for (name, e) in models {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            let base = cfg
                .pricing
                .models
                .get(name)
                .cloned()
                .unwrap_or_else(|| base_default.clone());
            let y = merge_pricing_rates(&base, e)
                .map_err(|msg| ConfigError::Message(format!("模型 {name}: {msg}")))?;
            models_map.insert(key(name), y);
        }
    }
    if models_map.is_empty() {
        pricing.remove(&key("models"));
    } else {
        pricing.insert(key("models"), Yaml::Mapping(models_map));
    }
    write_doc_and_reload(cfg, &doc)
}
