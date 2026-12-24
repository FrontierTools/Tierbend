//! 界面语言：配置项 `server.language` 为 `auto` / `zh` / `en`。
//!
//! `auto` 跟随操作系统语言（Windows 用 `GetUserDefaultLocaleName`，其它平台读 `LC_ALL` /
//! `LC_MESSAGES` / `LANG`），只有中文环境匹配中文，其余一律回落英语。
//! 英文翻译表与前端共用 `web/i18n_en.json`（模板用 `{0}`、`{1}` 占位）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

const EN_JSON: &str = include_str!("../../web/i18n_en.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh",
            Lang::En => "en",
        }
    }
}

pub fn default_language() -> String {
    "auto".into()
}

static ACTIVE: AtomicU8 = AtomicU8::new(0);

/// 进程当前生效语言（由已加载配置决定；未设置时按中文源文案处理）。
pub fn set_active(lang: Lang) {
    ACTIVE.store(match lang { Lang::Zh => 0, Lang::En => 1 }, Ordering::Relaxed);
}

pub fn active() -> Lang {
    match ACTIVE.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Zh,
    }
}

/// 按配置设置解析并更新进程当前语言。
pub fn apply_config(setting: &str) -> Lang {
    let lang = resolve_language(setting);
    set_active(lang);
    lang
}

/// 规范化配置里的语言设置，只接受 auto / zh / en，其余回落 auto。
pub fn normalize_setting(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "zh_cn" | "chinese" | "中文" => "zh".to_string(),
        "en" | "en-us" | "en_us" | "english" => "en".to_string(),
        _ => "auto".to_string(),
    }
}

#[cfg(windows)]
fn os_locale() -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultLocaleName(lpLocaleName: *mut u16, cchLocaleName: i32) -> i32;
    }
    let mut buf = [0u16; 85];
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if n > 0 {
        let s = String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)]);
        if !s.trim().is_empty() {
            return Some(s);
        }
    }
    None
}

#[cfg(not(windows))]
fn os_locale() -> Option<String> {
    None
}

fn env_locale() -> Option<String> {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 当前系统语言标识（如 `zh-CN`、`en-US`）。
pub fn system_locale() -> Option<String> {
    os_locale().or_else(env_locale)
}

/// 纯函数：按设置与系统语言解析最终语言。
pub fn resolve_language_with(setting: &str, locale: Option<&str>) -> Lang {
    match normalize_setting(setting).as_str() {
        "zh" => Lang::Zh,
        "en" => Lang::En,
        _ => match locale.map(|s| s.trim().to_ascii_lowercase()) {
            Some(loc) if loc.starts_with("zh") => Lang::Zh,
            _ => Lang::En,
        },
    }
}

/// 按当前配置与系统语言解析最终语言。
pub fn resolve_language(setting: &str) -> Lang {
    let loc = system_locale();
    resolve_language_with(setting, loc.as_deref())
}

struct EnTable {
    exact: HashMap<String, String>,
    patterns: Vec<(Regex, String)>,
}

fn table() -> &'static EnTable {
    static TABLE: OnceLock<EnTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        let raw: Value = serde_json::from_str(EN_JSON).unwrap_or(Value::Null);
        let mut exact = HashMap::new();
        let mut pats: Vec<(String, String)> = Vec::new();
        if let Some(obj) = raw.as_object() {
            for (k, v) in obj {
                let Some(vs) = v.as_str() else { continue };
                if k.contains("{0}")
                    || k.contains("{1}")
                    || k.contains("{2}")
                    || k.contains("{3}")
                    || k.contains("{4}")
                {
                    pats.push((k.clone(), vs.to_string()));
                } else {
                    exact.insert(k.clone(), vs.to_string());
                }
            }
        }
        // 更长的模板优先，避免短模板抢先匹配。
        pats.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
        let mut patterns = Vec::new();
        for (k, v) in pats {
            if let Some(re) = compile_pattern(&k) {
                patterns.push((re, v));
            }
        }
        EnTable { exact, patterns }
    })
}

fn compile_pattern(key: &str) -> Option<Regex> {
    let mut out = String::from("^");
    let mut idx = 0;
    let bytes = key.as_bytes();
    let mut i = 0;
    while i < key.len() {
        if i + 3 <= key.len() && bytes[i] == b'{' {
            if let Some(end) = key[i..].find('}') {
                let inner = &key[i + 1..i + end];
                if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit()) {
                    out.push_str("([\\s\\S]*?)");
                    idx += 1;
                    i += end + 1;
                    continue;
                }
            }
        }
        let ch = key[i..].chars().next()?;
        out.push_str(&regex::escape(&ch.to_string()));
        i += ch.len_utf8();
    }
    let _ = idx;
    out.push('$');
    Regex::new(&out).ok()
}

fn translate_depth(lang: Lang, s: &str, depth: usize) -> String {
    if lang == Lang::Zh || depth > 2 {
        return s.to_string();
    }
    let tb = table();
    if let Some(v) = tb.exact.get(s) {
        return v.clone();
    }
    for (re, tmpl) in &tb.patterns {
        if let Some(caps) = re.captures(s) {
            let mut out = String::new();
            let mut rest = tmpl.as_str();
            loop {
                let Some(pos) = rest.find('{') else {
                    out.push_str(rest);
                    break;
                };
                out.push_str(&rest[..pos]);
                let after = &rest[pos + 1..];
                let Some(end) = after.find('}') else {
                    out.push_str(&rest[pos..]);
                    break;
                };
                let inner = &after[..end];
                if inner.chars().all(|c| c.is_ascii_digit()) {
                    let n: usize = inner.parse().unwrap_or(usize::MAX);
                    if let Some(cap) = caps.get(n + 1) {
                        let arg = cap.as_str();
                        out.push_str(&translate_depth(lang, arg, depth + 1));
                    }
                    rest = &after[end + 1..];
                } else {
                    out.push('{');
                    out.push_str(inner);
                    out.push('}');
                    rest = &after[end + 1..];
                }
            }
            return out;
        }
    }
    s.to_string()
}

/// 把中文界面文案翻译为目标语言；中文原样返回，英文查表/模板匹配。
pub fn translate(lang: Lang, s: &str) -> String {
    translate_depth(lang, s, 0)
}

/// 用已翻译模板格式化参数（`{0}`/`{1}` 占位）。
pub fn fmt(lang: Lang, key: &str, args: &[String]) -> String {
    let tmpl = translate(lang, key);
    let mut out = String::new();
    let mut rest = tmpl.as_str();
    loop {
        let Some(pos) = rest.find('{') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[pos..]);
            break;
        };
        let inner = &after[..end];
        if let Ok(n) = inner.parse::<usize>() {
            if let Some(a) = args.get(n) {
                out.push_str(a);
            }
            rest = &after[end + 1..];
        } else {
            out.push('{');
            out.push_str(inner);
            out.push('}');
            rest = &after[end + 1..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_setting_and_system_locale() {
        assert_eq!(resolve_language_with("zh", Some("en-US")), Lang::Zh);
        assert_eq!(resolve_language_with("en", Some("zh-CN")), Lang::En);
        assert_eq!(resolve_language_with("auto", Some("zh-CN")), Lang::Zh);
        assert_eq!(resolve_language_with("auto", Some("zh_CN.UTF-8")), Lang::Zh);
        assert_eq!(resolve_language_with("auto", Some("en-US")), Lang::En);
        assert_eq!(resolve_language_with("auto", Some("ja-JP")), Lang::En);
        assert_eq!(resolve_language_with("auto", None), Lang::En);
        assert_eq!(normalize_setting(" ATO "), "auto");
        assert_eq!(normalize_setting("ZH"), "zh");
        assert_eq!(normalize_setting("en-US"), "en");
    }

    #[test]
    fn translates_exact_and_formatted_messages() {
        assert_eq!(translate(Lang::Zh, "供应商"), "供应商");
        assert_eq!(translate(Lang::En, "供应商"), "Providers");
        let msg = "模型 m1 不在聚合「全部供应商」的可用模型中";
        assert_eq!(
            translate(Lang::En, msg),
            "Model m1 is not among the available models of aggregation \"All providers\""
        );
        let fmt_msg = fmt(Lang::En, "供应商 {0} 至少需要一个账号", &["acme".to_string()]);
        assert_eq!(fmt_msg, "Provider acme needs at least one account");
        assert_eq!(translate(Lang::En, "未知内容保持原样"), "未知内容保持原样");
    }
}
