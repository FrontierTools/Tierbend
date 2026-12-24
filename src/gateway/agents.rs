//! 配置化 Agent 接入：每个 Agent 一个 YAML 注入清单（目标文件 + 写入字段）。
//!
//! 设计目标：新增/修改 Agent 接入方式只改 `assets/agents/*.yaml`，不改程序主体。
//! 启用前快照目标文件原文到 `.tierbend/agents.json`，停用按快照恢复。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use toml_edit::{DocumentMut, Item, Table, Value as TomlValue};

use crate::config::Config;

pub const BUILTIN_AGENTS: &[(&str, &str)] = &[
    ("claude-code", include_str!("../../assets/agents/claude-code.yaml")),
    ("claude-desktop", include_str!("../../assets/agents/claude-desktop.yaml")),
    ("codex", include_str!("../../assets/agents/codex.yaml")),
    ("antigravity", include_str!("../../assets/agents/antigravity.yaml")),
    ("grokbuild", include_str!("../../assets/agents/grokbuild.yaml")),
    ("opencode", include_str!("../../assets/agents/opencode.yaml")),
    ("openclaw", include_str!("../../assets/agents/openclaw.yaml")),
    ("hermes", include_str!("../../assets/agents/hermes.yaml")),
    ("pi", include_str!("../../assets/agents/pi.yaml")),
    ("mcode", include_str!("../../assets/agents/mcode.yaml")),
    ("kimi", include_str!("../../assets/agents/kimi.yaml")),
    ("dsh", include_str!("../../assets/agents/dsh.yaml")),
    ("omp", include_str!("../../assets/agents/omp.yaml")),
    ("copilot", include_str!("../../assets/agents/copilot.yaml")),
    ("workbuddy", include_str!("../../assets/agents/workbuddy.yaml")),
    ("codebuddy", include_str!("../../assets/agents/codebuddy.yaml")),
    ("zcode", include_str!("../../assets/agents/zcode.yaml")),
    ("qoder", include_str!("../../assets/agents/qoder.yaml")),
];

/// Claude 配置页槽位下拉的「跟随聚合默认模型」哨兵值。
pub const CLAUDE_SLOT_DEFAULT: &str = "__default__";
/// Claude 配置页槽位下拉的「官方原生模型（不映射）」哨兵值。
pub const CLAUDE_SLOT_OFFICIAL: &str = "__official__";
/// Claude Desktop `configLibrary` 中的稳定 profile UUID（新版桌面端要求 appliedId 与文件名均为 UUID）。
pub const CLAUDE_DESKTOP_PROFILE_ID: &str = "00000000-0000-4000-8000-000000157223";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendUnique {
    pub path: String,
    pub id_key: String,
    pub item: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupRule {
    /// 需要检查并可能移除的字段路径（点分）。
    pub path: String,
    /// 当前值以该前缀开头时移除（模板会渲染）。
    #[serde(default)]
    pub prefix: Option<String>,
    /// 当前值以该后缀结尾时移除（模板会渲染）。
    #[serde(default)]
    pub suffix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct InjectTarget {
    pub path: String,
    /// 可选候选路径（按顺序优先选用已存在的文件，都不存在时新建 `path`）
    #[serde(default)]
    pub path_candidates: Vec<String>,
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(default)]
    pub set: Map<String, Value>,
    #[serde(default)]
    pub append_unique: Vec<AppendUnique>,
    /// 写入前需要移除的键/表路径（用于清理旧注入或冲突字段）
    #[serde(default)]
    pub unset: Vec<String>,
    /// 写入后若值为空字符串则移除的键/表路径（槽位选择「官方原生模型」时不写入对应环境变量）
    #[serde(default)]
    pub unset_when_empty: Vec<String>,
    /// 仅当字段现有值匹配前缀/后缀时才移除（清理旧版注入，不误删用户自己的配置）
    #[serde(default)]
    pub cleanup: Vec<CleanupRule>,
    /// 由后端按当前路由/聚合动态注入的字段（claude_desktop_models / agy_models）
    #[serde(default)]
    pub inject: Vec<String>,
}

fn default_format() -> String {
    "json".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentAdapter {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub logo: String,
    /// root：客户端自行拼接 /v1/messages；v1：客户端使用 /v1 作为 base
    #[serde(default = "default_base")]
    pub base: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub experimental: bool,
    /// Agent 页面可配置的额外字段：haiku_model / context_window
    #[serde(default)]
    pub config_fields: Vec<String>,
    #[serde(default)]
    pub targets: Vec<InjectTarget>,
}

fn default_base() -> String {
    "root".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FileSnapshot {
    path: String,
    existed: bool,
    original: Option<String>,
    /// 注入写入后文件内容的哈希；用于停用时检测用户后续修改，避免覆盖
    #[serde(default)]
    after_hash: Option<u64>,
}

pub const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;
pub const MAX_OUTPUT_TOKENS: u64 = 1_000_000;
const MIN_CONTEXT_WINDOW: u64 = 1024;
const MAX_CONTEXT_WINDOW: u64 = 10_000_000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AgentState {
    enabled: bool,
    #[serde(default)]
    files: Vec<FileSnapshot>,
    /// 该客户端接入时选用的池内模型别名；None 表示跟随全局默认模型
    #[serde(default)]
    model: Option<String>,
    /// 该客户端接入时选用的聚合 id；None/空 表示默认聚合（全部供应商）
    #[serde(default)]
    aggregation: Option<String>,
    /// Claude 官方原生模型槽位映射；None 表示跟随默认模型
    #[serde(default)]
    haiku_model: Option<String>,
    #[serde(default)]
    sonnet_model: Option<String>,
    #[serde(default)]
    opus_model: Option<String>,
    #[serde(default)]
    fable_model: Option<String>,
    /// Codex / Antigravity 模型元数据中的上下文上限；None 使用默认 1M
    #[serde(default)]
    context_window: Option<u64>,
    /// 主配置文件路径覆盖（None 使用清单里的默认路径）
    #[serde(default)]
    config_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AgentStateFile {
    #[serde(default)]
    agents: IndexMap<String, AgentState>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentCard {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub logo: String,
    pub summary: String,
    pub experimental: bool,
    pub enabled: bool,
    pub model: Option<String>,
    pub aggregation: String,
    pub haiku_model: Option<String>,
    pub sonnet_model: Option<String>,
    pub opus_model: Option<String>,
    pub fable_model: Option<String>,
    pub context_window: Option<u64>,
    pub config_fields: Vec<String>,
    /// 已保存的主配置文件覆盖路径（None 表示使用默认路径）
    pub config_path: Option<String>,
    /// 当前默认主配置文件路径（展开 `~` / `{home}` 等变量后的绝对路径）
    pub default_config_path: String,
    pub files: Vec<String>,
}

/// Agent 页面配置弹窗保存的字段；空字符串表示清除该选择（回到默认）。
#[derive(Debug, Clone, Deserialize, Default)]
pub struct AgentConfigEdit {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub aggregation: Option<String>,
    #[serde(default)]
    pub haiku_model: Option<String>,
    #[serde(default)]
    pub sonnet_model: Option<String>,
    #[serde(default)]
    pub opus_model: Option<String>,
    #[serde(default)]
    pub fable_model: Option<String>,
    #[serde(default)]
    pub context_window: Option<u64>,
    /// 主配置文件路径覆盖；空字符串表示清除覆盖、回到默认路径
    #[serde(default)]
    pub config_path: Option<String>,
}

struct ClaudePoolModel {
    id: String,
    label: String,
    description: String,
    behaves_as: String,
}

#[derive(Debug, Clone)]
pub struct CodexOfficialAuth {
    pub access_token: String,
    pub account_id: Option<String>,
}

pub struct AgentRuntime {
    pub home: PathBuf,
    pub config_dir: PathBuf,
    local_appdata: PathBuf,
    roaming_appdata: PathBuf,
    adapters_dir: PathBuf,
    state_path: PathBuf,
}

impl AgentRuntime {
    pub fn new(cfg: &Config) -> Self {
        let config_dir = cfg
            .path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let home = std::env::var_os("TIERBEND_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let adapters_dir = std::env::var_os("TIERBEND_AGENTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| config_dir.join("agents"));
        let state_path = config_dir.join(".tierbend").join("agents.json");
        let local_appdata = std::env::var_os("TIERBEND_LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let roaming_appdata = std::env::var_os("TIERBEND_APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        Self {
            home,
            config_dir,
            local_appdata,
            roaming_appdata,
            adapters_dir,
            state_path,
        }
    }

    fn expand_path(&self, template: &str) -> PathBuf {
        let home_s = self.home.to_string_lossy().to_string();
        let s = template
            .replace("{home}", &home_s)
            .replace("{config_dir}", &self.config_dir.to_string_lossy())
            .replace("{localappdata}", &self.local_appdata.to_string_lossy())
            .replace("{appdata}", &self.roaming_appdata.to_string_lossy());
        let s = if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
            self.home.join(rest).to_string_lossy().to_string()
        } else {
            s
        };
        // 模板使用 `/` 分隔；Windows 上统一成 `\`，避免界面显示混合分隔符。
        #[cfg(windows)]
        let s = s.replace('/', "\\");
        let path = PathBuf::from(&s);
        if path.is_absolute() {
            path
        } else {
            self.config_dir.join(path)
        }
    }

    /// 清单里单个目标的默认展开路径（存在候选路径时优先使用已存在的候选文件）。
    fn target_default_path(&self, target: &InjectTarget) -> PathBuf {
        let mut path = self.expand_path(&target.path);
        if !target.path_candidates.is_empty() {
            if let Some(found) = target
                .path_candidates
                .iter()
                .map(|c| self.expand_path(c))
                .find(|p| p.is_file())
            {
                path = found;
            }
        }
        path
    }

    /// 该 Agent 主配置文件（第一个 target）的默认路径。
    fn default_config_path(&self, adapter: &AgentAdapter) -> PathBuf {
        adapter
            .targets
            .first()
            .map(|t| self.target_default_path(t))
            .unwrap_or_default()
    }

    pub fn with_home(mut self, home: PathBuf) -> Self {
        self.home = home;
        self
    }

    pub fn home_dir(&self) -> &Path {
        &self.home
    }

    /// 客户端 Claude Code 的配置目录（与 Agent 注入目标一致：`{home}/.claude`）。
    pub fn claude_config_dir(&self) -> PathBuf {
        self.home.join(".claude")
    }

    /// 客户端 Codex 的配置目录（`{home}/.codex`）。
    pub fn codex_config_dir(&self) -> PathBuf {
        self.home.join(".codex")
    }

    pub fn with_adapters_dir(mut self, dir: PathBuf) -> Self {
        self.adapters_dir = dir;
        self
    }

    pub fn with_state_path(mut self, path: PathBuf) -> Self {
        self.state_path = path;
        self
    }

    pub fn with_localappdata(mut self, dir: PathBuf) -> Self {
        self.local_appdata = dir;
        self
    }

    pub fn with_appdata(mut self, dir: PathBuf) -> Self {
        self.roaming_appdata = dir;
        self
    }

    pub fn adapters(&self) -> Vec<AgentAdapter> {
        let mut out: Vec<AgentAdapter> = Vec::new();
        if self.adapters_dir.is_dir() {
            let mut files: Vec<PathBuf> = fs::read_dir(&self.adapters_dir)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| matches!(p.extension().and_then(|s| s.to_str()), Some("yaml") | Some("yml")))
                .collect();
            files.sort();
            for path in files {
                if let Ok(text) = fs::read_to_string(&path) {
                    if let Ok(one) = serde_yaml::from_str::<OneOrMany>(&text) {
                        out.append(&mut one.into_vec());
                    }
                }
            }
        }
        if out.is_empty() {
            for (_id, text) in BUILTIN_AGENTS {
                if let Ok(one) = serde_yaml::from_str::<OneOrMany>(text) {
                    out.append(&mut one.into_vec());
                }
            }
        }
        // 固定展示顺序：原有四大 agent 在前，其余按 CC Switch 应用顺序。
        // 最终展示顺序另由 cards() 将已接入 Agent 置顶（同组内保持此顺序）。
        let order = [
            "claude-code", "claude-desktop", "codex", "antigravity",
            "grokbuild", "opencode", "openclaw", "hermes", "pi", "mcode",
            "kimi", "dsh", "omp", "copilot", "workbuddy", "codebuddy",
            "zcode", "qoder",
        ];
        out.sort_by_key(|a| {
            order
                .iter()
                .position(|x| *x == a.id)
                .map(|i| i as i32)
                .unwrap_or(100)
        });
        out
    }

    fn load_state(&self) -> AgentStateFile {
        fs::read_to_string(&self.state_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save_state(&self, st: &AgentStateFile) -> Result<(), String> {
        if let Some(parent) = self.state_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建状态目录失败: {e}"))?;
        }
        let text = serde_json::to_string_pretty(st).map_err(|e| e.to_string())?;
        fs::write(&self.state_path, text).map_err(|e| format!("写入状态失败: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.state_path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// Claude 官方登录凭据（只读 `~/.claude/.credentials.json` 的 accessToken）。
    /// 仅按请求临时只读转发，不保存、不刷新、不打印、不落盘；缺失或已过期返回 None。
    pub fn claude_official_access_token(&self) -> Option<String> {
        let path = self.home.join(".claude").join(".credentials.json");
        let text = fs::read_to_string(&path).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        let oauth = v
            .get("claudeAiOauth")
            .or_else(|| v.get("claude.ai_oauth"))?;
        let token = oauth
            .get("accessToken")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())?
            .to_string();
        if let Some(exp) = oauth.get("expiresAt").and_then(|e| e.as_i64()) {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            if exp <= now_ms {
                return None;
            }
        }
        Some(token)
    }

    /// Claude Desktop 官方模型列表：优先读本机 catalog.json 的 model_selector_config，
    /// 读不到时回落到内置 6 个官方模型 id；去重并只保留 `claude-(sonnet|opus|haiku|fable)-` 前缀。
    pub fn claude_desktop_official_models(&self) -> Vec<String> {
        let builtin: Vec<String> = [
            "claude-opus-5-6",
            "claude-opus-5-5",
            "claude-sonnet-5-6",
            "claude-sonnet-5-5",
            "claude-fable-5-2",
            "claude-haiku-5-5",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let catalog = self
            .local_appdata
            .join("Claude-3p")
            .join("model-catalog")
            .join("catalog.json");
        let mut out: Vec<String> = Vec::new();
        if let Ok(text) = fs::read_to_string(&catalog) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(configs) = v
                    .pointer("/surfaces/ccd/model_selector_config")
                    .and_then(Value::as_array)
                {
                    for cfg in configs {
                        let Some(models) = cfg.get("models").and_then(Value::as_array) else {
                            continue;
                        };
                        for m in models {
                            if m.get("section").and_then(Value::as_str) != Some("main") {
                                continue;
                            }
                            let offered = m
                                .get("offered_on")
                                .and_then(Value::as_array)
                                .is_some_and(|arr| arr.iter().any(|o| o.as_str() == Some("gateway")));
                            if !offered {
                                continue;
                            }
                            let Some(id) = m.get("id").and_then(Value::as_str) else {
                                continue;
                            };
                            let id = id.trim();
                            if id.starts_with("claude-")
                                && !out.iter().any(|x| x == id)
                                && is_claude_official_selector_id(id)
                            {
                                out.push(id.to_string());
                            }
                        }
                    }
                }
            }
        }
        if out.is_empty() {
            builtin
        } else {
            out
        }
    }

    /// Codex 官方登录凭据（只读 `~/.codex/auth.json`）。用于识别 Codex 经本机网关的官方模型请求。
    pub fn codex_official_auth(&self) -> Option<CodexOfficialAuth> {
        let path = self.home.join(".codex").join("auth.json");
        let text = fs::read_to_string(path).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        let tokens = v.get("tokens")?;
        let access_token = tokens
            .get("access_token")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())?
            .to_string();
        let account_id = tokens
            .get("account_id")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        Some(CodexOfficialAuth {
            access_token,
            account_id,
        })
    }

    /// 解析指定 Claude 客户端（claude-code / claude-desktop）当前配置中某个槽位
    /// （haiku / sonnet / opus / fable）映射到的池内模型别名。
    /// 两个客户端都发布标准 Anthropic 模型名，但各自槽位配置独立，必须按来源解析。
    pub fn claude_slot_alias(
        &self,
        cfg: &Config,
        scope: Option<&str>,
        agent_id: &str,
        family: &str,
    ) -> Option<String> {
        let adapter = self
            .adapters()
            .into_iter()
            .find(|a| a.id == agent_id)?;
        if !adapter.config_fields.iter().any(|f| f == "haiku_model") {
            return None;
        }
        let state = self.load_state();
        let saved_entry = state.agents.get(&adapter.id);
        let saved_aggregation = saved_entry
            .and_then(|s| s.aggregation.clone())
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "all".to_string());
        if !cfg.aggregation_exists(&saved_aggregation) {
            return None;
        }
        let saved_scope = if Config::is_default_aggregation(&saved_aggregation) {
            None
        } else {
            Some(saved_aggregation.as_str())
        };
        if saved_scope != scope {
            return None;
        }
        let route_models = cfg.aggregation_models_external(scope);
        if route_models.is_empty() {
            return None;
        }
        let saved_model = normalize_agent_model_choice(
            cfg,
            scope,
            &route_models,
            saved_entry.and_then(|s| s.model.as_deref()),
        );
        let default_model = saved_model
            .filter(|m| route_models.contains(m))
            .or_else(|| cfg.aggregation_default_model_name(scope))
            .or_else(|| cfg.aggregation_default_model(scope))?;
        let (haiku, sonnet, opus, fable, _) = resolve_claude_slot_models(
            cfg,
            scope,
            &route_models,
            saved_entry,
            &default_model,
        );
        let alias = match family.trim().to_ascii_lowercase().as_str() {
            "sonnet" => sonnet,
            "opus" => opus,
            "fable" => fable,
            _ => haiku,
        };
        if alias.is_empty() {
            None
        } else {
            Some(alias)
        }
    }

    /// 兼容旧调用：按 Claude Desktop 槽位解析。
    pub fn claude_desktop_slot_alias(
        &self,
        cfg: &Config,
        scope: Option<&str>,
        family: &str,
    ) -> Option<String> {
        self.claude_slot_alias(cfg, scope, "claude-desktop", family)
    }

    fn card_for(&self, a: &AgentAdapter, saved: Option<&AgentState>) -> AgentCard {
        let default_primary = self.default_config_path(a);
        let config_path = saved
            .and_then(|s| s.config_path.as_deref())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        let override_path = config_path.as_deref().map(|raw| self.expand_path(raw));
        let files = a
            .targets
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                if idx == 0 {
                    if let Some(path) = &override_path {
                        return path.clone();
                    }
                }
                self.target_default_path(t)
            })
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        let supports_haiku = a.config_fields.iter().any(|f| f == "haiku_model");
        let supports_sonnet = a.config_fields.iter().any(|f| f == "sonnet_model");
        let supports_opus = a.config_fields.iter().any(|f| f == "opus_model");
        let supports_fable = a.config_fields.iter().any(|f| f == "fable_model");
        let supports_context = a.config_fields.iter().any(|f| f == "context_window");
        AgentCard {
            enabled: saved.map(|s| s.enabled).unwrap_or(false),
            model: saved.and_then(|s| s.model.clone()),
            aggregation: saved
                .and_then(|s| s.aggregation.clone())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "all".into()),
            haiku_model: if supports_haiku {
                saved.and_then(|s| s.haiku_model.clone())
            } else {
                None
            },
            sonnet_model: if supports_sonnet {
                saved.and_then(|s| s.sonnet_model.clone())
            } else {
                None
            },
            opus_model: if supports_opus {
                saved.and_then(|s| s.opus_model.clone())
            } else {
                None
            },
            fable_model: if supports_fable {
                saved.and_then(|s| s.fable_model.clone())
            } else {
                None
            },
            context_window: if supports_context {
                Some(
                    saved
                        .and_then(|s| s.context_window)
                        .filter(|v| (*v >= MIN_CONTEXT_WINDOW) && (*v <= MAX_CONTEXT_WINDOW))
                        .unwrap_or(DEFAULT_CONTEXT_WINDOW),
                )
            } else {
                None
            },
            config_fields: a.config_fields.clone(),
            config_path,
            default_config_path: default_primary.to_string_lossy().to_string(),
            id: a.id.clone(),
            name: a.name.clone(),
            protocol: a.protocol.clone(),
            logo: a.logo.clone(),
            summary: a.summary.clone(),
            experimental: a.experimental,
            files,
        }
    }

    pub fn cards(&self) -> Vec<AgentCard> {
        let state = self.load_state();
        let mut cards: Vec<AgentCard> = self
            .adapters()
            .into_iter()
            .map(|a| {
                let saved = state.agents.get(&a.id);
                self.card_for(&a, saved)
            })
            .collect();
        // 已接入的 Agent 优先展示，组内保持适配器原始顺序（稳定排序）。
        cards.sort_by_key(|c| (!c.enabled, 0));
        cards
    }

    /// 保存 Agent 配置选择（不改动已接入文件；启用/重新写入时生效）。
    pub fn configure(
        &self,
        cfg: &Config,
        id: &str,
        edit: &AgentConfigEdit,
    ) -> Result<Value, String> {
        let adapter = self
            .adapters()
            .into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| format!("未找到 Agent 接入清单: {id}"))?;
        let mut state = self.load_state();
        let entry = state.agents.entry(adapter.id.clone()).or_default();

        let chosen_aggregation = match edit.aggregation.as_deref() {
            Some(raw) => {
                let t = raw.trim();
                let v = if t.is_empty() { "all" } else { t };
                if !cfg.aggregation_exists(v) {
                    return Err(format!("未找到聚合: {v}"));
                }
                v.to_string()
            }
            None => entry
                .aggregation
                .clone()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "all".into()),
        };
        if !cfg.aggregation_exists(&chosen_aggregation) {
            return Err(format!("未找到聚合: {chosen_aggregation}"));
        }
        let models: Vec<String> =
            cfg.aggregation_models_external(Some(&chosen_aggregation));
        let actual_default = cfg.aggregation_default_model(Some(&chosen_aggregation));
        let default_name = cfg.aggregation_default_model_name(Some(&chosen_aggregation));
        let normalize = |raw: Option<&str>| -> Option<String> {
            let t = raw?.trim();
            if t.is_empty() {
                return None;
            }
            if models.iter().any(|m| m == t) {
                return Some(t.to_string());
            }
            let resolved = cfg.resolve_model_name(t, Some(&chosen_aggregation));
            if actual_default.as_deref() == Some(resolved.as_str()) {
                if let Some(dn) = default_name.as_deref() {
                    return Some(dn.to_string());
                }
            }
            Some(t.to_string())
        };
        let agg_label = if Config::is_default_aggregation(&chosen_aggregation) {
            "全部供应商".to_string()
        } else {
            chosen_aggregation.clone()
        };

        let chosen_model = match edit.model.as_deref() {
            Some(raw) => normalize(Some(raw)),
            None => entry.model.clone().and_then(|v| normalize(Some(&v))),
        };
        if let Some(m) = chosen_model.as_deref() {
            if !models.iter().any(|x| x == m) {
                return Err(format!("模型 {m} 不在聚合「{agg_label}」的可用模型中"));
            }
        }

        let pick_slot = |label: &str,
                         input: Option<&str>,
                         current: Option<&String>|
         -> Result<Option<String>, String> {
            let raw = match input {
                Some(raw) => Some(raw.trim().to_string()),
                None => current.cloned(),
            };
            let Some(raw) = raw else { return Ok(None) };
            let raw = raw.trim();
            if raw.is_empty() {
                return Ok(None);
            }
            if raw == CLAUDE_SLOT_OFFICIAL || raw == CLAUDE_SLOT_DEFAULT {
                return Ok(Some(raw.to_string()));
            }
            let chosen = normalize(Some(raw));
            if let Some(h) = chosen.as_deref() {
                if !models.iter().any(|x| x == h) {
                    return Err(format!("{label} 模型 {h} 不在聚合「{agg_label}」的可用模型中"));
                }
            }
            Ok(chosen)
        };

        let supports = |field: &str| adapter.config_fields.iter().any(|f| f == field);
        let haiku_model = if supports("haiku_model") {
            pick_slot("Haiku", edit.haiku_model.as_deref(), entry.haiku_model.as_ref())?
        } else {
            None
        };
        let sonnet_model = if supports("sonnet_model") {
            pick_slot("Sonnet", edit.sonnet_model.as_deref(), entry.sonnet_model.as_ref())?
        } else {
            None
        };
        let opus_model = if supports("opus_model") {
            pick_slot("Opus", edit.opus_model.as_deref(), entry.opus_model.as_ref())?
        } else {
            None
        };
        let fable_model = if supports("fable_model") {
            pick_slot("Fable", edit.fable_model.as_deref(), entry.fable_model.as_ref())?
        } else {
            None
        };

        let supports_context = adapter.config_fields.iter().any(|f| f == "context_window");
        let context_window = if supports_context {
            match edit.context_window {
                Some(v) => {
                    if !(MIN_CONTEXT_WINDOW..=MAX_CONTEXT_WINDOW).contains(&v) {
                        return Err(format!(
                            "上下文上限必须在 {MIN_CONTEXT_WINDOW} 到 {MAX_CONTEXT_WINDOW} tokens 之间"
                        ));
                    }
                    Some(v)
                }
                None => entry.context_window.clone(),
            }
        } else {
            None
        };

        // 配置文件路径：空字符串/与默认路径一致时清空覆盖；否则保存用户输入（支持 ~ 与 {home} 等变量）。
        let config_path = match edit.config_path.as_deref() {
            Some(raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    None
                } else {
                    let expanded = self.expand_path(t);
                    if expanded == self.default_config_path(&adapter) {
                        None
                    } else if expanded.is_dir() {
                        return Err("配置文件路径不能指向目录".into());
                    } else {
                        Some(t.to_string())
                    }
                }
            }
            None => entry.config_path.clone(),
        };

        entry.aggregation = Some(chosen_aggregation.clone());
        entry.model = chosen_model;
        entry.haiku_model = haiku_model;
        entry.sonnet_model = sonnet_model;
        entry.opus_model = opus_model;
        entry.fable_model = fable_model;
        entry.context_window = context_window;
        entry.config_path = config_path;
        let saved_config_path = entry.config_path.clone();
        self.save_state(&state)?;
        Ok(json!({
            "ok": true,
            "agent": adapter.id,
            "aggregation": chosen_aggregation,
            "config_path": saved_config_path,
        }))
    }

    fn plan(
        &self,
        cfg: &Config,
        id: &str,
        model_override: Option<&str>,
        aggregation_override: Option<&str>,
    ) -> Result<Plan, String> {
        let adapter = self
            .adapters()
            .into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| format!("未找到 Agent 接入清单: {id}"))?;
        let state = self.load_state();
        let saved_entry = state.agents.get(&adapter.id);
        // 未显式指定时沿用该 Agent 已保存的模型/聚合选择
        let saved_model = saved_entry.and_then(|s| s.model.clone());
        let saved_aggregation = saved_entry
            .and_then(|s| s.aggregation.clone())
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "all".to_string());
        let chosen_aggregation = match aggregation_override {
            Some(raw) => {
                let t = raw.trim();
                if t.is_empty() { "all".to_string() } else { t.to_string() }
            }
            None => saved_aggregation,
        };
        if !cfg.aggregation_exists(&chosen_aggregation) {
            return Err(format!("未找到聚合: {chosen_aggregation}"));
        }
        let scope = if Config::is_default_aggregation(&chosen_aggregation) {
            None
        } else {
            Some(chosen_aggregation.as_str())
        };
        // Some("") 表示显式清除本客户端的模型选择、回到该聚合默认模型
        let raw_choice = match model_override {
            Some(raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            }
            None => saved_model,
        };
        let route_models: Vec<String> = cfg.aggregation_models_external(scope);
        if route_models.is_empty() {
            return Err(format!(
                "聚合 {} 没有可用模型路由，请先为所选供应商配置模型路由",
                if Config::is_default_aggregation(&chosen_aggregation) { "全部供应商" } else { &chosen_aggregation }
            ));
        }
        let actual_default = cfg.aggregation_default_model(scope);
        let default_name = cfg.aggregation_default_model_name(scope);
        let normalize = |raw: Option<String>| normalize_agent_model_choice(
            cfg,
            scope,
            &route_models,
            raw.as_deref(),
        );
        let chosen_model = normalize(raw_choice);
        if let Some(m) = chosen_model.as_deref() {
            if !route_models.iter().any(|x| x == m) {
                return Err(format!(
                    "Agent 模型 {m} 不在所选聚合 {} 的可用模型中",
                    if Config::is_default_aggregation(&chosen_aggregation) { "全部供应商" } else { &chosen_aggregation }
                ));
            }
        }
        let default_model = chosen_model
            .clone()
            .or_else(|| default_name.clone())
            .or_else(|| actual_default.clone())
            .ok_or_else(|| "所选聚合没有默认模型，无法注入".to_string())?;
        // Claude Code / Claude Desktop 的 Tierbend 模式：
        // - 官方模型保持可见并直达 Anthropic（不再发布槽位映射名）；
        // - 聚合池模型用独立命名追加：Claude Code 为 `tb-claude-<slug>[1m]`，
        //   Desktop 为 `claude-fable-tb-<6位>`；
        // - Claude Code 子 Agent 默认模型指向聚合池默认模型；Desktop 子 Agent 跟随主模型。
        let claude_subagent_model = claude_code_agg_model_id(&default_model);
        let mut claude_pool_models: Vec<ClaudePoolModel> = Vec::new();
        let mut claude_desktop_models: Vec<(String, Option<String>)> = Vec::new();
        for id in self.claude_desktop_official_models() {
            claude_desktop_models.push((id, None));
        }
        let ordered_pool: Vec<&String> = ordered_models_with(&route_models, &default_model);
        for m in ordered_pool {
            let actual = cfg.resolve_model_name(m, scope);
            let Some(route) = cfg.route_for_aggregation(&actual, scope) else {
                continue;
            };
            let Some(first_target) = route.targets.first() else {
                continue;
            };
            let provider = first_target.provider.clone();
            let upstream = first_target.upstream_model.clone();
            claude_pool_models.push(ClaudePoolModel {
                id: claude_code_agg_model_id(m),
                label: format!("{m}（{provider}）"),
                description: format!("{provider} · {upstream} · 1M"),
                behaves_as: "claude-sonnet-5-5".to_string(),
            });
            let desktop_id = claude_desktop_agg_id(&actual);
            if claude_desktop_models.iter().any(|(n, _)| n == &desktop_id) {
                return Err(format!(
                    "Claude Desktop 聚合模型 id 冲突: {desktop_id}（模型 {actual}）"
                ));
            }
            claude_desktop_models.push((desktop_id, Some(format!("{provider} / {m}"))));
        }
        if claude_desktop_models.len() > 200 {
            return Err(format!(
                "Claude Desktop 模型列表超过 200 项（当前 {} 项）",
                claude_desktop_models.len()
            ));
        }
        let claude_slots: Vec<(String, String)> = Vec::new();
        let claude_desktop_official_ids: [(String, String); 4] = [
            ("haiku".to_string(), String::new()),
            ("sonnet".to_string(), String::new()),
            ("opus".to_string(), String::new()),
            ("fable".to_string(), String::new()),
        ];
        let haiku_model = String::new();
        let sonnet_model = String::new();
        let opus_model = String::new();
        let fable_model = String::new();
        let claude_code_model = claude_subagent_model.clone();
        let claude_code_haiku = String::new();
        let claude_code_sonnet = String::new();
        let claude_code_opus = String::new();
        let claude_code_fable = String::new();
        let claude_code_subagent = claude_subagent_model.clone();
        let claude_code_subagent_force = if claude_code_subagent.is_empty() { "" } else { "1" };
        // 上下文上限默认 1M，Codex / Antigravity 可在 Agent 页面单独配置；输出固定支持 1M
        let context_window = saved_entry
            .and_then(|s| s.context_window)
            .filter(|v| (MIN_CONTEXT_WINDOW..=MAX_CONTEXT_WINDOW).contains(v))
            .unwrap_or(DEFAULT_CONTEXT_WINDOW);
        let host = if cfg.server.host == "0.0.0.0" || cfg.server.host.is_empty() {
            "127.0.0.1"
        } else {
            cfg.server.host.as_str()
        };
        let root_base = format!("http://{host}:{}", cfg.server.port);
        let (root_url, v1_url) = if Config::is_default_aggregation(&chosen_aggregation) {
            (root_base.clone(), format!("{root_base}/v1"))
        } else {
            let r = format!("{root_base}/agg/{chosen_aggregation}");
            let v = format!("{r}/v1");
            (r, v)
        };
        let api_key = cfg
            .server
            .client_keys
            .first()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .ok_or_else(|| "未配置客户端密钥（server.client_keys）".to_string())?;
        let base_url = if adapter.base == "v1" {
            v1_url.clone()
        } else {
            root_url.clone()
        };
        let catalog_path = adapter
            .targets
            .iter()
            .find(|t| t.format.eq_ignore_ascii_case("codex_catalog"))
            .map(|t| self.expand_path(&t.path).to_string_lossy().to_string())
            .unwrap_or_default();
        let official_models = if adapter
            .targets
            .iter()
            .any(|t| t.format.eq_ignore_ascii_case("codex_catalog"))
        {
            load_codex_official_models(&self.home.join(".codex"))
        } else {
            Vec::new()
        };
        let reasoning_levels_by_model: Vec<(String, Vec<String>)> = route_models
            .iter()
            .map(|model| {
                let actual = cfg.resolve_model_name(model, scope);
                let mut levels: Vec<String> = Vec::new();
                if let Some(route) = cfg.route_for_aggregation(&actual, scope) {
                    for target in &route.targets {
                        if let Some(provider) = cfg.providers.get(&target.provider) {
                            if !provider.supports_reasoning_effort {
                                continue;
                            }
                            for level in provider.effective_reasoning_levels() {
                                if !levels.contains(&level) {
                                    levels.push(level);
                                }
                            }
                        }
                    }
                }
                (model.clone(), crate::config::normalize_reasoning_effort_levels(&levels))
            })
            .collect();
        let reasoning_default_by_model: Vec<(String, String)> = route_models
            .iter()
            .filter_map(|model| {
                let actual = cfg.resolve_model_name(model, scope);
                let levels = reasoning_levels_by_model
                    .iter()
                    .find(|(m, _)| m == model)
                    .map(|(_, l)| l.as_slice())
                    .unwrap_or(&[]);
                if levels.is_empty() {
                    return None;
                }
                let mut chosen: Option<String> = None;
                if let Some(route) = cfg.route_for_aggregation(&actual, scope) {
                    for target in &route.targets {
                        if let Some(provider) = cfg.providers.get(&target.provider) {
                            if !provider.supports_reasoning_effort {
                                continue;
                            }
                            if let Some(def) = provider.default_reasoning_effort() {
                                if levels.iter().any(|l| l == &def) {
                                    chosen = Some(def);
                                    break;
                                }
                            }
                        }
                    }
                }
                let fallback = if levels.iter().any(|l| l == "high") {
                    "high".to_string()
                } else {
                    levels.last().cloned().unwrap_or_default()
                };
                Some((model.clone(), chosen.unwrap_or(fallback)))
            })
            .collect();
        let templates = Templates {
            root_url: &root_url,
            v1_url: &v1_url,
            base_url: &base_url,
            api_key: &api_key,
            default_model: &default_model,
            haiku_model: &haiku_model,
            sonnet_model: &sonnet_model,
            opus_model: &opus_model,
            fable_model: &fable_model,
            claude_code_model: &claude_code_model,
            claude_code_haiku: &claude_code_haiku,
            claude_code_sonnet: &claude_code_sonnet,
            claude_code_opus: &claude_code_opus,
            claude_code_fable: &claude_code_fable,
            claude_code_subagent: &claude_code_subagent,
            claude_code_subagent_force,
            claude_slots: &claude_slots,
            claude_desktop_official_ids: &claude_desktop_official_ids,
            claude_subagent_model: &claude_subagent_model,
            claude_pool_models: &claude_pool_models,
            claude_desktop_models: &claude_desktop_models,
            route_models: &route_models,
            reasoning_levels_by_model: &reasoning_levels_by_model,
            reasoning_default_by_model: &reasoning_default_by_model,
            official_models: &official_models,
            catalog_path: &catalog_path,
            context_window,
            max_output_tokens: MAX_OUTPUT_TOKENS,
        };
        let config_override = saved_entry
            .and_then(|s| s.config_path.as_deref())
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let mut targets = Vec::new();
        for (idx, target) in adapter.targets.iter().enumerate() {
            let path = if idx == 0 {
                match config_override {
                    Some(raw) => self.expand_path(raw),
                    None => self.target_default_path(target),
                }
            } else {
                self.target_default_path(target)
            };
            let existed = path.is_file();
            let current = if existed {
                fs::read_to_string(&path)
                    .map_err(|e| format!("读取 {} 失败: {e}", path.display()))?
            } else {
                String::new()
            };
            let patched = patch_content(&target.format, &current, target, &templates)?;
            targets.push(PreparedTarget {
                path_str: path.to_string_lossy().to_string(),
                path,
                existed,
                current,
                patched,
            });
        }
        Ok(Plan {
            root_url,
            v1_url,
            default_model,
            haiku_model,
            sonnet_model,
            opus_model,
            fable_model,
            context_window,
            api_key,
            aggregation: chosen_aggregation,
            adapter,
            targets,
            model_selection: chosen_model,
            config_path: config_override.map(str::to_string),
        })
    }

    /// 只读预览：目标文件、动作（create/modify/noop）、增删行数、脱敏 diff；不写任何文件。
    pub fn preview(
        &self,
        cfg: &Config,
        id: &str,
        model_override: Option<&str>,
    ) -> Result<Value, String> {
        self.preview_with_aggregation(cfg, id, model_override, None)
    }

    pub fn preview_with_aggregation(
        &self,
        cfg: &Config,
        id: &str,
        model_override: Option<&str>,
        aggregation_override: Option<&str>,
    ) -> Result<Value, String> {
        let plan = self.plan(cfg, id, model_override, aggregation_override)?;
        let mask = mask_secret(&plan.api_key);
        let files: Vec<Value> = plan
            .targets
            .iter()
            .map(|t| {
                let action = if !t.existed {
                    "create"
                } else if t.current == t.patched {
                    "noop"
                } else {
                    "modify"
                };
                let (diff_lines, added, removed) = line_diff(&t.current, &t.patched, 120);
                let diff = diff_lines.join("\n").replace(&plan.api_key, &mask);
                json!({
                    "path": t.path_str,
                    "action": action,
                    "added_lines": added,
                    "removed_lines": removed,
                    "diff": diff,
                })
            })
            .collect();
        Ok(json!({
            "ok": true,
            "dry_run": true,
            "agent": plan.adapter.id,
            "name": plan.adapter.name,
            "root_url": plan.root_url,
            "v1_url": plan.v1_url,
            "default_model": plan.default_model,
            "model_selection": plan.model_selection,
            "haiku_model": plan.haiku_model,
            "sonnet_model": plan.sonnet_model,
            "opus_model": plan.opus_model,
            "fable_model": plan.fable_model,
            "context_window": plan.context_window,
            "aggregation": plan.aggregation,
            "config_path": plan.config_path,
            "api_key_masked": mask,
            "files": files,
        }))
    }

    /// 写入客户端配置（建议由上层先 preview 并经用户确认后调用）。
    pub fn enable(
        &self,
        cfg: &Config,
        id: &str,
        model_override: Option<&str>,
    ) -> Result<Value, String> {
        self.enable_with_aggregation(cfg, id, model_override, None)
    }

    pub fn enable_with_aggregation(
        &self,
        cfg: &Config,
        id: &str,
        model_override: Option<&str>,
        aggregation_override: Option<&str>,
    ) -> Result<Value, String> {
        let Plan {
            root_url,
            v1_url,
            default_model,
            haiku_model,
            sonnet_model,
            opus_model,
            fable_model,
            context_window,
            api_key,
            aggregation,
            adapter,
            targets,
            model_selection,
            config_path,
        } = self.plan(cfg, id, model_override, aggregation_override)?;
        let mut state = self.load_state();
        let entry = state.agents.entry(adapter.id.clone()).or_default();
        let mut details: Vec<Value> = Vec::new();
        for t in &targets {
            if !entry.files.iter().any(|f| f.path == t.path_str) {
                entry.files.push(FileSnapshot {
                    path: t.path_str.clone(),
                    existed: t.existed,
                    original: if t.existed {
                        Some(t.current.clone())
                    } else {
                        None
                    },
                    after_hash: None,
                });
            }
            if let Some(parent) = t.path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("创建目录 {} 失败: {e}", parent.display()))?;
            }
            fs::write(&t.path, &t.patched)
                .map_err(|e| format!("写入 {} 失败: {e}", t.path.display()))?;
            let hash = hash_content(&t.patched);
            if let Some(snap) = entry.files.iter_mut().find(|f| f.path == t.path_str) {
                snap.after_hash = Some(hash);
            }
            let action = if !t.existed {
                "create"
            } else if t.current == t.patched {
                "noop"
            } else {
                "modify"
            };
            details.push(json!({"path": t.path_str, "action": action}));
        }
        entry.enabled = true;
        let saved_model = model_selection.clone();
        entry.model = model_selection;
        entry.aggregation = Some(aggregation.clone());
        let files: Vec<String> = entry.files.iter().map(|f| f.path.clone()).collect();
        self.save_state(&state)?;
        Ok(json!({
            "ok": true,
            "agent": adapter.id,
            "root_url": root_url,
            "v1_url": v1_url,
            "default_model": default_model,
            "model_selection": saved_model,
            "haiku_model": haiku_model,
            "sonnet_model": sonnet_model,
            "opus_model": opus_model,
            "fable_model": fable_model,
            "context_window": context_window,
            "aggregation": aggregation,
            "config_path": config_path,
            "api_key_masked": mask_secret(&api_key),
            "files": files,
            "details": details,
        }))
    }

    /// 停用预览：将恢复/删除哪些文件、哪些文件在接入后被修改过。
    pub fn preview_disable(&self, id: &str) -> Value {
        let state = self.load_state();
        let Some(entry) = state.agents.get(id) else {
            return json!({
                "ok": true,
                "dry_run": true,
                "agent": id,
                "enabled": false,
                "files": [],
                "conflicts": [],
            });
        };
        let mut files = Vec::new();
        let mut conflicts = Vec::new();
        for snap in &entry.files {
            let path = Path::new(&snap.path);
            let current = if path.is_file() {
                fs::read_to_string(path).ok()
            } else {
                None
            };
            let modified = match (snap.after_hash, &current) {
                (Some(expected), Some(text)) => hash_content(text) != expected,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if modified {
                conflicts.push(snap.path.clone());
            }
            files.push(json!({
                "path": snap.path,
                "action": if snap.existed { "restore" } else { "delete" },
                "existed": snap.existed,
                "modified_since_inject": modified,
            }));
        }
        json!({
            "ok": true,
            "dry_run": true,
            "agent": id,
            "enabled": entry.enabled,
            "files": files,
            "conflicts": conflicts,
        })
    }

    pub fn disable(&self, id: &str) -> Result<Value, String> {
        self.disable_with(id, false)
    }

    /// 按快照恢复。默认检测“接入后用户又改过文件”的冲突并拒绝覆盖；force=true 才强制恢复。
    pub fn disable_with(&self, id: &str, force: bool) -> Result<Value, String> {
        let mut state = self.load_state();
        let Some(entry) = state.agents.get_mut(id) else {
            return Ok(json!({"ok": true, "agent": id, "enabled": false}));
        };
        let files = entry.files.clone();
        if !force {
            let mut conflicts: Vec<String> = Vec::new();
            for snap in &files {
                if let Some(expected) = snap.after_hash {
                    let path = Path::new(&snap.path);
                    let current = if path.is_file() {
                        fs::read_to_string(path).ok().map(|t| hash_content(&t))
                    } else {
                        None
                    };
                    if current != Some(expected) {
                        conflicts.push(snap.path.clone());
                    }
                }
            }
            if !conflicts.is_empty() {
                return Err(format!(
                    "以下文件在接入后被修改，已停止恢复以免覆盖：{}；确认可覆盖后使用强制恢复",
                    conflicts.join("、")
                ));
            }
        }
        for snap in &files {
            let path = Path::new(&snap.path);
            if snap.existed {
                if let Some(original) = &snap.original {
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    fs::write(path, original)
                        .map_err(|e| format!("恢复 {} 失败: {e}", path.display()))?;
                }
            } else if path.is_file() {
                let _ = fs::remove_file(path);
            }
        }
        entry.enabled = false;
        entry.files.clear();
        self.save_state(&state)?;
        Ok(json!({
            "ok": true,
            "agent": id,
            "enabled": false,
            "restored_files": files.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        }))
    }
}

struct PreparedTarget {
    path: PathBuf,
    path_str: String,
    existed: bool,
    current: String,
    patched: String,
}

struct Plan {
    root_url: String,
    v1_url: String,
    default_model: String,
    haiku_model: String,
    sonnet_model: String,
    opus_model: String,
    fable_model: String,
    context_window: u64,
    api_key: String,
    aggregation: String,
    adapter: AgentAdapter,
    targets: Vec<PreparedTarget>,
    model_selection: Option<String>,
    config_path: Option<String>,
}

fn hash_content(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn mask_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.is_empty() {
        return "(空)".into();
    }
    if chars.len() <= 10 {
        return "***".into();
    }
    let prefix: String = chars.iter().take(6).collect();
    let suffix: String = chars.iter().skip(chars.len() - 3).collect();
    format!("{prefix}…{suffix}")
}

/// 行级 diff（LCS）；超大文件退化为整段替换，输出带 +/- 前缀的摘要。
fn line_diff(old: &str, new: &str, max_lines: usize) -> (Vec<String>, usize, usize) {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut out: Vec<String> = Vec::new();
    if a.len() * b.len() > 400_000 {
        for line in &a {
            out.push(format!("- {line}"));
            removed += 1;
        }
        for line in &b {
            out.push(format!("+ {line}"));
            added += 1;
        }
        out.truncate(max_lines);
        return (out, added, removed);
    }
    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(format!("  {}", a[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(format!("- {}", a[i]));
            removed += 1;
            i += 1;
        } else {
            out.push(format!("+ {}", b[j]));
            added += 1;
            j += 1;
        }
    }
    while i < n {
        out.push(format!("- {}", a[i]));
        removed += 1;
        i += 1;
    }
    while j < m {
        out.push(format!("+ {}", b[j]));
        added += 1;
        j += 1;
    }
    if out.len() > max_lines {
        let hidden = out.len() - max_lines;
        out.truncate(max_lines);
        out.push(format!("… 其余 {hidden} 行省略"));
    }
    (out, added, removed)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(AgentAdapter),
    Many(Vec<AgentAdapter>),
}

impl OneOrMany {
    fn into_vec(self) -> Vec<AgentAdapter> {
        match self {
            OneOrMany::One(a) => vec![a],
            OneOrMany::Many(v) => v,
        }
    }
}

struct Templates<'a> {
    root_url: &'a str,
    v1_url: &'a str,
    base_url: &'a str,
    api_key: &'a str,
    default_model: &'a str,
    haiku_model: &'a str,
    sonnet_model: &'a str,
    opus_model: &'a str,
    fable_model: &'a str,
    claude_code_model: &'a str,
    claude_code_haiku: &'a str,
    claude_code_sonnet: &'a str,
    claude_code_opus: &'a str,
    claude_code_fable: &'a str,
    claude_code_subagent: &'a str,
    claude_code_subagent_force: &'a str,
    claude_slots: &'a [(String, String)],
    claude_desktop_official_ids: &'a [(String, String)],
    claude_subagent_model: &'a str,
    claude_pool_models: &'a [ClaudePoolModel],
    /// Claude Desktop `inferenceModels` 条目：(name, labelOverride)
    claude_desktop_models: &'a [(String, Option<String>)],
    route_models: &'a [String],
    /// 每个对外模型名对应的上游原生思考强度档位（路由目标供应商声明的并集）
    reasoning_levels_by_model: &'a [(String, Vec<String>)],
    /// 每个对外模型名对应的默认思考档位（显式配置 > high > 最高档）
    reasoning_default_by_model: &'a [(String, String)],
    official_models: &'a [Value],
    catalog_path: &'a str,
    context_window: u64,
    max_output_tokens: u64,
}

fn render(value: &str, t: &Templates<'_>) -> String {
    let mut out = value
        .replace("{root_url}", t.root_url)
        .replace("{v1_url}", t.v1_url)
        .replace("{base_url}", t.base_url)
        .replace("{api_key}", t.api_key)
        .replace("{default_model}", t.default_model)
        .replace("{haiku_model}", t.haiku_model)
        .replace("{sonnet_model}", t.sonnet_model)
        .replace("{opus_model}", t.opus_model)
        .replace("{fable_model}", t.fable_model)
        .replace("{claude_code_model}", t.claude_code_model)
        .replace("{claude_code_haiku}", t.claude_code_haiku)
        .replace("{claude_code_sonnet}", t.claude_code_sonnet)
        .replace("{claude_code_opus}", t.claude_code_opus)
        .replace("{claude_code_fable}", t.claude_code_fable)
        .replace("{claude_code_subagent}", t.claude_code_subagent)
        .replace("{claude_code_subagent_force}", t.claude_code_subagent_force)
        .replace("{claude_subagent_model}", t.claude_subagent_model)
        .replace("{catalog_path}", t.catalog_path)
        .replace("{context_window}", &t.context_window.to_string())
        .replace("{max_output_tokens}", &t.max_output_tokens.to_string());
    // 支持 ${ENV} 读取环境变量（例如自定义 key 变量）
    let re = regex::Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").unwrap();
    let env_expanded = re.replace_all(&out, |caps: &regex::Captures| {
        std::env::var(&caps[1]).unwrap_or_default()
    });
    out = env_expanded.into_owned();
    out
}

/// Claude 官方原生模型名不再写死在代码里：按“最新可用官方模型/预设值”推导。
/// 用户配置在聚合里加入的官方同名模型（例如 `claude-opus-5-7`）或 `claude_official_models`
/// 覆盖项优先；否则回落到内置的保守默认（仅用来生成合法 Anthropic 角色 route 名，
/// 网关不会真的请求 Anthropic）。这样 Claude 发布新一代模型时，槽位映射仍能发布
/// 可被客户端识别、且映射回池内模型的别名，旧代际的请求也继续按角色解析。
pub fn claude_official_model_default(family: &str, desktop: bool) -> String {
    match family.trim().to_ascii_lowercase().as_str() {
        // Claude Code 使用点版本目录 ID（识别最新输出上限）；Desktop 使用代际 route ID。
        "sonnet" => if desktop { "claude-sonnet-5" } else { "claude-sonnet-5-5" }.to_string(),
        "opus" => if desktop { "claude-opus-5" } else { "claude-opus-5-5" }.to_string(),
        "fable" => if desktop { "claude-fable-5" } else { "claude-fable-5-2" }.to_string(),
        _ => "claude-haiku-5-5".to_string(),
    }
}

/// 汇总可用于推导 Claude 官方模型名的候选：用户显式覆盖 + 当前聚合内模型别名 + 路由上游模型名。
pub fn claude_official_model_overrides(cfg: &Config) -> std::collections::HashMap<String, String> {
    cfg.claude_official_models
        .iter()
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.clone()))
        .collect()
}

pub fn claude_official_model_candidates(cfg: &Config, scope: Option<&str>) -> Vec<String> {
    let mut out = cfg.aggregation_models_external(scope);
    for alias in &out.clone() {
        let resolved = cfg.resolve_model_name(alias, scope);
        if let Some(route) = cfg.route_for_aggregation(&resolved, scope) {
            for t in route.targets {
                out.push(t.upstream_model);
            }
        }
    }
    out
}

/// 从可选模型名列表/覆盖配置中解析某一 Claude 角色当前应发布的官方模型 ID。
/// 规则：显式覆盖 > 聚合/路由中出现的同类官方角色模型（版本号最新者） > 内置默认。
pub fn resolve_claude_official_model(
    family: &str,
    overrides: &std::collections::HashMap<String, String>,
    candidates: &[String],
    desktop: bool,
) -> String {
    let family = family.trim().to_ascii_lowercase();
    if let Some(v) = overrides.get(&family) {
        let t = v.trim();
        if !t.is_empty() {
            return strip_one_m_for_route(t).to_string();
        }
    }
    // 在候选模型里找 `claude-{family}-...` 的官方角色名（去掉 [1m]），
    // 与内置默认比较版本号，取最新者（旧模型候选不会把已更新的默认拉回去）。
    let prefix = format!("claude-{family}-");
    let default_id = claude_official_model_default(&family, desktop);
    let default_base = strip_one_m_for_route(&default_id).to_ascii_lowercase();
    let default_ver = claude_version_tuple(&default_base, &prefix);
    let mut best: Option<(Vec<u32>, String)> = None;
    for raw in candidates {
        let normalized = raw.trim().to_ascii_lowercase();
        let id = normalized.strip_prefix("anthropic/").unwrap_or(&normalized);
        let id = strip_one_m_for_route(id).to_ascii_lowercase().replace('.', "-");
        let Some(rest) = id.strip_prefix(&prefix) else { continue };
        // 只取 numeric 版本号（丢弃 1m/日期以外的角色拼写差异）；无数字的候选跳过
        if !rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        let version = version_numbers(rest);
        if version.is_empty() {
            continue;
        }
        // 只比较主/次版本，并据此重建规范 ID，避免把日期/构建号后缀发布给客户端。
        let key: Vec<u32> = version.iter().take(2).copied().collect();
        let normalized_id = match key.as_slice() {
            [major, minor, ..] => format!("{prefix}{major}-{minor}"),
            [major] => format!("{prefix}{major}"),
            _ => continue,
        };
        if best.as_ref().map(|(v, _)| key > *v).unwrap_or(true) {
            best = Some((key, normalized_id));
        }
    }
    let chosen = best
        .filter(|(v, _)| {
            let dv: Vec<u32> = default_ver.iter().take(2).copied().collect();
            *v > dv
        })
        .map(|(_, id)| id)
        .unwrap_or(default_base);
    if desktop {
        return desktop_route_id_from_model(&chosen, &family);
    }
    chosen
}

/// 将推导出的官方模型名规整为 Claude Desktop 校验器接受的代际 route ID：
/// 非 haiku 家族取主版本号（5-5 → 5、6-1 → 6），haiku 保留目录写法（claude-haiku-5-5）。
fn desktop_route_id_from_model(model: &str, family: &str) -> String {
    let family = family.trim().to_ascii_lowercase();
    let prefix = format!("claude-{family}-");
    let normalized = strip_one_m_for_route(model).to_ascii_lowercase().replace('.', "-");
    let Some(rest) = normalized.strip_prefix(&prefix) else {
        return claude_official_model_default(&family, true);
    };
    if family == "haiku" {
        return format!("{prefix}{rest}");
    }
    let major: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !major.is_empty() {
        return format!("{prefix}{major}");
    }
    // 没有数字代际（例如 fable 自定义名）时回落到内置 Desktop 默认
    claude_official_model_default(&family, true)
}

fn claude_version_tuple(id: &str, prefix: &str) -> Vec<u32> {
    id.strip_prefix(prefix)
        .map(version_numbers)
        .unwrap_or_default()
}

fn version_numbers(rest: &str) -> Vec<u32> {
    rest.split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u32>().ok())
        .collect()
}

fn strip_one_m_for_route(model: &str) -> &str {
    let t = model.trim();
    if t.len() >= 4 && t[t.len() - 4..].eq_ignore_ascii_case("[1m]") {
        t[..t.len() - 4].trim_end()
    } else {
        t
    }
}

/// Claude Desktop 的 gateway profile 校验器只接受标准 Anthropic 模型 route 名
/// （`claude-{role}-*` 或 `anthropic/claude-*`），非法名字会被移除导致模型菜单为空。
/// 每个槽位发布官方形态 route 名（按最新可用官方模型推导），池内模型显示在
/// `labelOverride`；网关再按槽位配置把这些 route 名解析回池内模型别名。
pub fn claude_desktop_model_id_for(_alias: &str, family: &str, official_model: &str) -> String {
    let family = family.trim().to_ascii_lowercase();
    let raw = strip_one_m_for_route(official_model);
    if raw.trim().is_empty() {
        return claude_official_model_default(&family, true);
    }
    desktop_route_id_from_model(raw, &family)
}

/// 供 Agent 配置页展示的动态官方模型名（Claude Code / Claude Desktop 各自一套）。
pub fn claude_official_models_ui(cfg: &Config) -> Value {
    let overrides = claude_official_model_overrides(cfg);
    let mut candidates = claude_official_model_candidates(cfg, None);
    for id in cfg.aggregations.keys() {
        candidates.extend(claude_official_model_candidates(cfg, Some(id.as_str())));
    }
    let mut families = serde_json::Map::new();
    for family in ["haiku", "sonnet", "opus", "fable"] {
        let code = resolve_claude_official_model(family, &overrides, &candidates, false);
        let desktop = resolve_claude_official_model(family, &overrides, &candidates, true);
        families.insert(
            family.to_string(),
            json!({
                "code": format!("{code}[1m]"),
                "desktop": desktop,
            }),
        );
    }
    Value::Object(families)
}

/// 默认（未映射到其他原生槽位）使用 haiku 家族。
pub fn claude_desktop_model_id(alias: &str, official_model: &str) -> String {
    claude_desktop_model_id_for(alias, "haiku", official_model)
}

/// 保留 `claude-{family}-*` 的安全 route 形状；客户端只接受标准 Anthropic 角色名。
fn normalize_claude_route_id(raw: &str, family: &str, desktop: bool) -> String {
    let t = strip_one_m_for_route(raw).to_ascii_lowercase();
    let prefix = format!("claude-{}-", family.trim().to_ascii_lowercase());
    if t.starts_with(&prefix) && t.len() > prefix.len() {
        t
    } else {
        resolve_claude_official_model(family, &Default::default(), &[], desktop)
    }
}

/// Claude Code 的模型能力表按客户端模型名查；发布标准 Anthropic 角色别名（带 `[1m]`
/// 标记确保按 1M 上下文计算）并由网关按已保存槽位映射回池内模型。直接写池内别名会被
/// Claude Code 标成 unrecognized_model，并按兜底能力（如 max_tokens=32000）处理。
/// 官方模型 ID 由 `resolve_claude_official_model` 动态推导（不再写死某一代小版本）。
pub fn claude_code_model_alias_for(family: &str, official_model: &str) -> String {
    let id = normalize_claude_route_id(official_model, family, false);
    format!("{id}[1m]")
}

/// Claude Code 聚合模型 slug：对外别名小写、非 `[a-z0-9._-]` 替换为 `-`、去首尾 `-`。
pub fn claude_agg_slug(alias: &str) -> String {
    let mut out = String::new();
    for ch in alias.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// Claude Code 可选的聚合池模型 id：`tb-claude-<slug>[1m]`。
pub fn claude_code_agg_model_id(alias: &str) -> String {
    format!("tb-claude-{}[1m]", claude_agg_slug(alias))
}

/// Claude Desktop 可选的聚合池模型 id：`claude-fable-tb-<FNV-1a-64(真实别名) % 1_000_000 补零 6 位>`。
pub fn claude_desktop_agg_id(route_alias: &str) -> String {
    let hash = hash_content(route_alias.trim());
    format!("claude-fable-tb-{:06}", hash % 1_000_000)
}

/// 判断原始模型名是否形如 Tierbend 聚合模型 id（Claude Code 或 Desktop）。
pub fn is_claude_agg_model_id(raw: &str) -> bool {
    let no_suffix = strip_one_m_for_route(raw);
    if no_suffix.starts_with("tb-claude-") {
        return true;
    }
    let Some(rest) = no_suffix.strip_prefix("claude-") else {
        return false;
    };
    let Some(rest) = rest
        .strip_prefix("sonnet-tb-")
        .or_else(|| rest.strip_prefix("opus-tb-"))
        .or_else(|| rest.strip_prefix("haiku-tb-"))
        .or_else(|| rest.strip_prefix("fable-tb-"))
    else {
        return false;
    };
    rest.len() == 6 && rest.bytes().all(|b| b.is_ascii_digit())
}

/// Desktop catalog 官方模型 id 的形状：`claude-(sonnet|opus|haiku|fable)-` 前缀且非聚合 id。
fn is_claude_official_selector_id(id: &str) -> bool {
    if is_claude_agg_model_id(id) {
        return false;
    }
    let lower = id.to_ascii_lowercase();
    ["sonnet", "opus", "haiku", "fable"]
        .iter()
        .any(|f| lower.starts_with(&format!("claude-{f}-")))
}

/// 将聚合模型 id 解码为当前聚合里的池内模型别名。
/// Claude Code 用 `tb-claude-<slug>` 匹配对外别名；Desktop 用 `claude-fable-tb-<6位>` 匹配真实路由别名。
pub fn resolve_claude_agg_model(cfg: &Config, scope: Option<&str>, raw: &str) -> Option<String> {
    let no_suffix = strip_one_m_for_route(raw);
    let id = no_suffix.strip_prefix("anthropic/").unwrap_or(no_suffix);
    if let Some(slug) = id.strip_prefix("tb-claude-") {
        if slug.is_empty() {
            return None;
        }
        for alias in cfg.aggregation_models_external(scope) {
            if claude_agg_slug(&alias) != slug {
                continue;
            }
            let resolved = cfg.resolve_model_name(&alias, scope);
            if cfg.route_for_aggregation(&resolved, scope).is_some() {
                return Some(resolved);
            }
        }
        return None;
    }
    if !is_claude_agg_model_id(id) {
        return None;
    }
    for actual in cfg.aggregation_models(scope) {
        if claude_desktop_agg_id(&actual) == id {
            let resolved = cfg.resolve_model_name(&actual, scope);
            if cfg.route_for_aggregation(&resolved, scope).is_some() {
                return Some(resolved);
            }
        }
    }
    None
}

/// 将槽位配置里的模型名归一化为当前聚合的池内路由别名。
fn normalize_agent_model_choice(
    cfg: &Config,
    scope: Option<&str>,
    route_models: &[String],
    raw: Option<&str>,
) -> Option<String> {
    let t = raw?.trim();
    if t.is_empty() {
        return None;
    }
    if route_models.iter().any(|m| m == t) {
        return Some(t.to_string());
    }
    let resolved = cfg.resolve_model_name(t, scope);
    if cfg.aggregation_default_model(scope).as_deref() == Some(resolved.as_str()) {
        if let Some(dn) = cfg.aggregation_default_model_name(scope) {
            return Some(dn);
        }
    }
    Some(t.to_string())
}

/// 解析 Claude 四个原生槽位的实际池内模型别名（空串表示不映射）。
/// 返回 `(haiku, sonnet, opus, fable, slots)`；`slots` 按 Haiku→Sonnet→Opus→Fable 去重发布列表。
fn resolve_claude_slot_models(
    cfg: &Config,
    scope: Option<&str>,
    route_models: &[String],
    saved_entry: Option<&AgentState>,
    default_model: &str,
) -> (String, String, String, String, Vec<(String, String)>) {
    let resolve_slot = |saved: Option<&String>, default_haiku: bool| -> Option<String> {
        let raw = saved.map(|s| s.trim()).unwrap_or("");
        match raw {
            CLAUDE_SLOT_OFFICIAL => None,
            CLAUDE_SLOT_DEFAULT => Some(default_model.to_string()),
            "" => default_haiku.then(|| default_model.to_string()),
            alias => {
                if let Some(n) =
                    normalize_agent_model_choice(cfg, scope, route_models, Some(alias))
                {
                    if route_models.iter().any(|m| m == &n) {
                        return Some(n);
                    }
                }
                default_haiku.then(|| default_model.to_string())
            }
        }
    };
    let haiku = resolve_slot(saved_entry.and_then(|s| s.haiku_model.as_ref()), true)
        .unwrap_or_default();
    let sonnet = resolve_slot(saved_entry.and_then(|s| s.sonnet_model.as_ref()), false)
        .unwrap_or_default();
    let opus = resolve_slot(saved_entry.and_then(|s| s.opus_model.as_ref()), false)
        .unwrap_or_default();
    let fable = resolve_slot(saved_entry.and_then(|s| s.fable_model.as_ref()), false)
        .unwrap_or_default();
    // 槽位顺序：Haiku 优先（默认模型置顶），随后 Sonnet / Opus / Fable；未映射的槽位不发布。
    let mut slots: Vec<(String, String)> = Vec::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (family, alias) in [
        ("haiku", &haiku),
        ("sonnet", &sonnet),
        ("opus", &opus),
        ("fable", &fable),
    ] {
        if !alias.is_empty() && seen.insert(alias.as_str()) {
            slots.push((family.to_string(), alias.clone()));
        }
    }
    (haiku, sonnet, opus, fable, slots)
}

fn ordered_models<'a>(t: &'a Templates<'_>) -> Vec<&'a String> {
    ordered_models_with(t.route_models, t.default_model)
}

fn ordered_models_with<'a>(route_models: &'a [String], default_model: &str) -> Vec<&'a String> {
    let mut out: Vec<&String> = route_models.iter().collect();
    if let Some(pos) = out.iter().position(|m| m.as_str() == default_model) {
        let item = out.remove(pos);
        out.insert(0, item);
    }
    out
}

fn json_model_ids(t: &Templates<'_>) -> Vec<String> {
    ordered_models(t).into_iter().map(|m| m.to_string()).collect()
}

fn model_reasoning_levels<'a>(t: &'a Templates<'_>, model: &str) -> &'a [String] {
    t.reasoning_levels_by_model
        .iter()
        .find(|(m, _)| m == model)
        .map(|(_, levels)| levels.as_slice())
        .unwrap_or(&[])
}

fn model_default_reasoning(t: &Templates<'_>, model: &str) -> Option<String> {
    t.reasoning_default_by_model
        .iter()
        .find(|(m, _)| m == model)
        .map(|(_, d)| d.clone())
}

fn ensure_json_object<'a>(
    root: &'a mut Value,
    path: &str,
    label: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    if !root.is_object() {
        return Err(format!("{label} 配置顶层不是 JSON 对象"));
    }
    let mut cur = root;
    for part in path.split('.').filter(|s| !s.is_empty()) {
        if !cur.is_object() {
            *cur = json!({});
        }
        let obj = cur.as_object_mut().unwrap();
        let entry = obj.entry(part.to_string()).or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        cur = entry;
    }
    cur.as_object_mut()
        .ok_or_else(|| format!("{label} 配置路径 {path} 不是对象"))
}

fn apply_json_target(doc: &mut Value, target: &InjectTarget, t: &Templates<'_>) -> Result<(), String> {
    for path in &target.unset {
        remove_json_path(doc, path);
    }
    for rule in &target.cleanup {
        remove_json_path_if_match(doc, rule, t);
    }
    for (path, value) in &target.set {
        set_json_path(doc, path, render_value(value, t))?;
    }
    for path in &target.unset_when_empty {
        if json_get_path(doc, path)
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().is_empty())
        {
            remove_json_path(doc, path);
        }
    }
    for au in &target.append_unique {
        let item = render_value(&au.item, t);
        let id_val = item.get(&au.id_key).cloned().unwrap_or(Value::Null);
        let arr = ensure_json_array(doc, &au.path)?;
        if !arr
            .iter()
            .any(|v| v.get(&au.id_key).cloned().unwrap_or(Value::Null) == id_val)
        {
            arr.push(item);
        }
    }
    apply_json_injections(doc, target, t)
}

fn apply_json_injections(doc: &mut Value, target: &InjectTarget, t: &Templates<'_>) -> Result<(), String> {
    for inject in &target.inject {
        match inject.as_str() {
            "claude_code_picker" => {
                // `/model` 菜单只列当前已映射的池内模型（按槽位去重），避免 Claude Code
                // 内置的四个角色行与实际转发模型不一致；行 model 用角色别名，Claude Code
                // 会经 ANTHROPIC_DEFAULT_<ROLE>_MODEL 解析到网关发布的标准模型名。
                let options: Vec<Value> = t
                    .claude_slots
                    .iter()
                    .map(|(family, alias)| {
                        let title = match family.as_str() {
                            "sonnet" => "Sonnet",
                            "opus" => "Opus",
                            "fable" => "Fable",
                            _ => "Haiku",
                        };
                        json!({
                            "model": family,
                            "label": format!("{title} · {alias}"),
                            "description": format!("Tierbend · {alias} · 1M"),
                        })
                    })
                    .collect();
                let replace = !options.is_empty();
                set_json_path(
                    doc,
                    "modelPicker",
                    json!({"replaceBuiltInOptions": replace, "options": options}),
                )?;
            }
            "claude_desktop_models" => {
                if t.claude_slots.is_empty() {
                    return Err("Claude Desktop 至少需要一个槽位映射；请将 Haiku 或其他槽位设为聚合模型或跟随默认模型".into());
                }
                let mut seen_aliases: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let mut entries: Vec<Value> = Vec::new();
                let official_for = |family: &str| -> String {
                    t.claude_desktop_official_ids
                        .iter()
                        .find(|(f, _)| f == family)
                        .map(|(_, m)| m.clone())
                        .unwrap_or_else(|| resolve_claude_official_model(family, &Default::default(), &[], true))
                };
                for (family, alias) in t.claude_slots {
                    if !seen_aliases.insert(alias.as_str()) {
                        continue;
                    }
                    entries.push(json!({
                        "name": claude_desktop_model_id_for(alias, family, &official_for(family)),
                        "labelOverride": alias,
                    }));
                }
                set_json_path(doc, "inferenceModels", Value::Array(entries))?;
            }
            "claude_code_codex_picker" => {
                // 内置官方模型行保持可见（replaceBuiltInOptions=false）；聚合池模型以
                // `tb-claude-<slug>[1m]` 作为额外 option 追加进 `/model`。
                let options: Vec<Value> = t
                    .claude_pool_models
                    .iter()
                    .map(|m| {
                        json!({
                            "model": m.id,
                            "label": m.label,
                            "description": m.description,
                            "behavesAs": m.behaves_as,
                        })
                    })
                    .collect();
                set_json_path(
                    doc,
                    "modelPicker",
                    json!({"replaceBuiltInOptions": false, "options": options}),
                )?;
            }
            "claude_desktop_codex_models" => {
                // 官方模型条目在前（第一项即主模型），聚合池条目随后；全部写成对象，
                // 带 supports1m/prefer1m，池条目额外带 labelOverride。
                let entries: Vec<Value> = t
                    .claude_desktop_models
                    .iter()
                    .map(|(name, label)| match label {
                        Some(label) => json!({
                            "name": name,
                            "labelOverride": label,
                            "supports1m": true,
                            "prefer1m": true,
                        }),
                        None => json!({
                            "name": name,
                            "supports1m": true,
                            "prefer1m": true,
                        }),
                    })
                    .collect();
                set_json_path(doc, "inferenceModels", Value::Array(entries))?;
            }
            "claude_desktop_meta" => {
                // 保留其它 profile，去掉旧版无效的 `tierbend` 条目并写入稳定 UUID 条目。
                let arr = ensure_json_array(doc, "entries")?;
                arr.retain(|entry| {
                    !matches!(
                        entry.get("id").and_then(Value::as_str),
                        Some("tierbend") | Some(CLAUDE_DESKTOP_PROFILE_ID)
                    )
                });
                arr.push(json!({"id": CLAUDE_DESKTOP_PROFILE_ID, "name": "Tierbend"}));
            }
            "agy_models" => {
                let entries: Vec<Value> = ordered_models(t)
                    .into_iter()
                    .map(|alias| {
                        json!({
                            "modelId": alias,
                            "displayName": alias,
                            "maxTokens": t.context_window,
                            "maxOutputTokens": t.max_output_tokens,
                            "supportsThinking": !model_reasoning_levels(t, alias).is_empty(),
                        })
                    })
                    .collect();
                if entries.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 Antigravity 模型列表".into());
                }
                set_json_path(
                    doc,
                    "models",
                    json!({"defaultModelId": t.default_model, "list": entries}),
                )?;
            }
            "opencode_provider" => {
                let mut models = Map::new();
                for id in json_model_ids(t) {
                    models.insert(
                        id.clone(),
                        json!({
                            "name": id,
                            "limit": {"context": t.context_window, "output": t.max_output_tokens},
                        }),
                    );
                }
                if models.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 OpenCode 模型".into());
                }
                let providers = ensure_json_object(doc, "provider", "OpenCode")?;
                providers.insert(
                    "tierbend".into(),
                    json!({
                        "npm": "@ai-sdk/openai-compatible",
                        "name": "Tierbend",
                        "options": {"baseURL": t.v1_url, "apiKey": t.api_key},
                        "models": Value::Object(models),
                    }),
                );
            }
            "openclaw_provider" => {
                let list: Vec<Value> = json_model_ids(t)
                    .into_iter()
                    .map(|id| json!({"id": id, "name": id, "contextWindow": t.context_window}))
                    .collect();
                if list.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 OpenClaw 模型".into());
                }
                let root = doc
                    .as_object_mut()
                    .ok_or_else(|| "OpenClaw 配置顶层不是对象".to_string())?;
                let models_node = root
                    .entry("models".to_string())
                    .or_insert_with(|| json!({"mode": "merge", "providers": {}}));
                if !models_node.is_object() {
                    *models_node = json!({"mode": "merge", "providers": {}});
                }
                let models_obj = models_node.as_object_mut().unwrap();
                models_obj
                    .entry("mode".to_string())
                    .or_insert_with(|| json!("merge"));
                let providers = models_obj
                    .entry("providers".to_string())
                    .or_insert_with(|| json!({}));
                if !providers.is_object() {
                    *providers = json!({});
                }
                providers.as_object_mut().unwrap().insert(
                    "tierbend".into(),
                    json!({
                        "baseUrl": t.v1_url,
                        "apiKey": t.api_key,
                        "api": "openai-completions",
                        "models": list,
                    }),
                );
            }
            "hermes_provider" => {
                let mut models = Map::new();
                for id in json_model_ids(t) {
                    models.insert(id.clone(), json!({"context_length": t.context_window}));
                }
                if models.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 Hermes 模型".into());
                }
                let arr = ensure_json_array(doc, "custom_providers")?;
                arr.retain(|entry| entry.get("name").and_then(Value::as_str) != Some("tierbend"));
                arr.push(json!({
                    "name": "tierbend",
                    "base_url": t.v1_url,
                    "api_key": t.api_key,
                    "api_mode": "chat_completions",
                    "model": t.default_model,
                    "models": Value::Object(models),
                }));
            }
            "pi_provider" => {
                let models: Vec<Value> = json_model_ids(t)
                    .into_iter()
                    .map(|id| {
                        json!({
                            "id": id,
                            "name": id,
                            "contextWindow": t.context_window,
                            "maxTokens": t.max_output_tokens,
                        })
                    })
                    .collect();
                if models.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 Pi 模型".into());
                }
                let providers = ensure_json_object(doc, "providers", "Pi")?;
                providers.insert(
                    "tierbend".into(),
                    json!({
                        "name": "Tierbend",
                        "baseUrl": t.v1_url,
                        "api": "openai-completions",
                        "apiKey": t.api_key,
                        "models": models,
                    }),
                );
            }
            "omp_provider" => {
                let models: Vec<Value> = json_model_ids(t)
                    .into_iter()
                    .map(|id| {
                        json!({"id": id, "name": id, "contextWindow": t.context_window})
                    })
                    .collect();
                if models.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 Oh My Pi 模型".into());
                }
                let providers = ensure_json_object(doc, "providers", "Oh My Pi")?;
                providers.insert(
                    "tierbend".into(),
                    json!({
                        "baseUrl": t.v1_url,
                        "apiKey": t.api_key,
                        "api": "openai-completions",
                        "models": models,
                    }),
                );
            }
            "mcode_provider" => {
                let mut models = Map::new();
                for id in json_model_ids(t) {
                    models.insert(id.clone(), json!({"name": id}));
                }
                if models.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 MiniMax Code 模型".into());
                }
                let custom = ensure_json_object(doc, "custom_provider", "MiniMax Code")?;
                custom.insert(
                    "tierbend".into(),
                    json!({
                        "name": "Tierbend",
                        "kind": "custom",
                        "enabled": true,
                        "api": "openai-completions",
                        "options": {"baseURL": t.v1_url, "apiKey": t.api_key},
                        "models": Value::Object(models),
                    }),
                );
            }
            "copilot_provider" => {
                let root = doc
                    .as_object_mut()
                    .ok_or_else(|| "Copilot CLI providers.json 顶层不是对象".to_string())?;
                if !root.get("providers").is_some_and(Value::is_array) {
                    root.insert("providers".into(), json!([]));
                }
                if !root.get("models").is_some_and(Value::is_array) {
                    root.insert("models".into(), json!([]));
                }
                let providers = root.get_mut("providers").unwrap().as_array_mut().unwrap();
                providers.retain(|p| p.get("name").and_then(Value::as_str) != Some("tierbend"));
                providers.push(json!({
                    "name": "tierbend",
                    "type": "openai",
                    "wireApi": "completions",
                    "baseUrl": t.v1_url,
                    "apiKey": t.api_key,
                }));
                let ids = json_model_ids(t);
                if ids.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 Copilot CLI 模型".into());
                }
                let models = root.get_mut("models").unwrap().as_array_mut().unwrap();
                models.retain(|m| m.get("provider").and_then(Value::as_str) != Some("tierbend"));
                for id in ids {
                    models.push(json!({"id": id, "provider": "tierbend", "name": id}));
                }
            }
            "workbuddy_provider" => {
                let ids = json_model_ids(t);
                if ids.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 WorkBuddy 模型".into());
                }
                let url = format!("{}/chat/completions", t.v1_url.trim_end_matches('/'));
                let root = doc
                    .as_object_mut()
                    .ok_or_else(|| "WorkBuddy models.json 顶层不是对象".to_string())?;
                let existing = root
                    .get("models")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut kept: Vec<Value> = existing
                    .into_iter()
                    .filter(|m| {
                        m.get("ccSwitchProviderId").and_then(Value::as_str) != Some("tierbend")
                    })
                    .collect();
                for id in &ids {
                    let conflict = kept.iter().any(|m| m.get("id").and_then(Value::as_str) == Some(id.as_str()));
                    if conflict {
                        return Err(format!("WorkBuddy 模型 id 已被其他配置占用: {id}"));
                    }
                    kept.push(json!({
                        "id": id,
                        "name": "Tierbend",
                        "vendor": "Tierbend",
                        "url": url,
                        "apiKey": t.api_key,
                        "supportsToolCall": true,
                        "supportsReasoning": !model_reasoning_levels(t, id).is_empty(),
                        "ccSwitchProviderId": "tierbend",
                    }));
                }
                root.insert("models".into(), Value::Array(kept));
                if let Some(Value::Array(avail)) = root.get_mut("availableModels") {
                    if !avail.is_empty() {
                        for id in &ids {
                            if !avail.iter().any(|v| v.as_str() == Some(id.as_str())) {
                                avail.push(json!(id));
                            }
                        }
                    }
                }
            }
            "codebuddy_provider" => {
                let ids = json_model_ids(t);
                if ids.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 CodeBuddy 模型".into());
                }
                let url = format!("{}/chat/completions", t.v1_url.trim_end_matches('/'));
                let root = doc
                    .as_object_mut()
                    .ok_or_else(|| "CodeBuddy models.json 顶层不是对象".to_string())?;
                let existing = root
                    .get("models")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut kept: Vec<Value> = existing
                    .into_iter()
                    .filter(|m| m.get("vendor").and_then(Value::as_str) != Some("Tierbend"))
                    .collect();
                for id in &ids {
                    let conflict = kept.iter().any(|m| m.get("id").and_then(Value::as_str) == Some(id.as_str()));
                    if conflict {
                        return Err(format!("CodeBuddy 模型 id 已被其他配置占用: {id}"));
                    }
                    kept.push(json!({
                        "id": id,
                        "name": id,
                        "vendor": "Tierbend",
                        "url": url,
                        "apiKey": t.api_key,
                        "supportsToolCall": true,
                        "supportsReasoning": !model_reasoning_levels(t, id).is_empty(),
                    }));
                }
                root.insert("models".into(), Value::Array(kept));
                if let Some(Value::Array(avail)) = root.get_mut("availableModels") {
                    if !avail.is_empty() {
                        for id in &ids {
                            if !avail.iter().any(|v| v.as_str() == Some(id.as_str())) {
                                avail.push(json!(id));
                            }
                        }
                    }
                }
            }
            "zcode_provider" => {
                let ids = json_model_ids(t);
                if ids.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 ZCode 模型".into());
                }
                // 每个模型按上游原生档位生成推荐规则（providerModelRules）：
                // reasoningLevel.values 列出原生档位，map 把档位写成 Chat 入站的 reasoning_effort。
                let model_rules: Vec<Value> = ids
                    .iter()
                    .filter_map(|id| {
                        let levels = model_reasoning_levels(t, id);
                        if levels.is_empty() {
                            return None;
                        }
                        let values: Vec<String> = levels
                            .iter()
                            .map(|l| if l == "none" { "disabled".to_string() } else { l.clone() })
                            .collect();
                        Some(json!({
                            "providerId": "tierbend",
                            "modelId": id,
                            "config": {
                                "enabled": true,
                                "optionSpecs": {
                                    "reasoningLevel": {
                                        "values": values,
                                        "map": "{\"reasoning_effort\": reasoningLevel == \"disabled\" ? \"none\" : reasoningLevel}"
                                    }
                                }
                            }
                        }))
                    })
                    .collect();
                let root = doc
                    .as_object_mut()
                    .ok_or_else(|| "ZCode provider_config.json 顶层不是对象".to_string())?;
                match root.get("schemaVersion") {
                    None => {
                        root.insert("schemaVersion".into(), json!(1));
                    }
                    Some(v) if v.as_i64() == Some(1) => {}
                    Some(_) => return Err("ZCode provider_config.json 的 schemaVersion 不受支持".into()),
                }
                let cfg = root
                    .entry("config".to_string())
                    .or_insert_with(|| json!({}));
                if !cfg.is_object() {
                    return Err("ZCode provider_config.json 的 config 不是对象".into());
                }
                let cfg_obj = cfg.as_object_mut().unwrap();
                {
                    let mcr = cfg_obj
                        .entry("modelConfigRules".to_string())
                        .or_insert_with(|| json!({"providerModelRules": [], "manualProviderModelRules": []}));
                    if let Some(obj) = mcr.as_object_mut() {
                        for key in ["providerModelRules", "manualProviderModelRules"] {
                            if !obj.get(key).is_some_and(Value::is_array) {
                                obj.insert(key.into(), json!([]));
                            }
                        }
                    }
                }
                let pcr = cfg_obj
                    .entry("providerConfigRules".to_string())
                    .or_insert_with(|| json!({}));
                if !pcr.is_object() {
                    return Err("ZCode provider_config.json 的 providerConfigRules 不是对象".into());
                }
                let pcr_obj = pcr.as_object_mut().unwrap();
                let rules = pcr_obj
                    .entry("providerRules".to_string())
                    .or_insert_with(|| json!([]));
                if !rules.is_array() {
                    return Err("ZCode provider_config.json 的 providerRules 不是数组".into());
                }
                let arr = rules.as_array_mut().unwrap();
                arr.retain(|r| r.get("providerId").and_then(Value::as_str) != Some("tierbend"));
                arr.push(json!({
                    "providerId": "tierbend",
                    "providerName": "Tierbend",
                    "enabled": true,
                    "config": {
                        "group": "standard-personal",
                        "access": {"type": "api-key", "apiKey": t.api_key},
                        "personalModelIds": ids,
                        "modelOrder": ids,
                        "api": {"type": "openai-chat-completions", "baseUrl": t.v1_url},
                    }
                }));
                // 重写 tierbend 的模型规则：清掉旧条目（含手动规则，避免同一 provider/model
                // 同时出现在两个数组触发 ZCode 校验错误），再写入本次生成的推荐规则。
                if let Some(obj) = cfg_obj
                    .get_mut("modelConfigRules")
                    .and_then(Value::as_object_mut)
                {
                    for key in ["providerModelRules", "manualProviderModelRules"] {
                        if let Some(arr) = obj.get_mut(key).and_then(Value::as_array_mut) {
                            arr.retain(|r| {
                                r.get("providerId").and_then(Value::as_str) != Some("tierbend")
                            });
                        }
                    }
                    if let Some(arr) = obj
                        .get_mut("providerModelRules")
                        .and_then(Value::as_array_mut)
                    {
                        arr.extend(model_rules);
                    }
                }
            }
            "qoder_provider" => {
                let ids = json_model_ids(t);
                if ids.is_empty() {
                    return Err("当前聚合没有模型路由，无法写入 Qoder 模型".into());
                }
                let models: Vec<Value> = ids
                    .into_iter()
                    .map(|id| {
                        json!({
                            "model": id,
                            "displayName": id,
                            "contextWindow": t.context_window,
                            "maxOutputTokens": t.max_output_tokens,
                            "capabilities": {"tools": true, "vision": false, "thinking": {"modes": []}},
                        })
                    })
                    .collect();
                let providers = ensure_json_object(doc, "providers", "Qoder")?;
                providers.insert(
                    "tierbend".into(),
                    json!({
                        "displayName": "Tierbend",
                        "type": "openai-compatible",
                        "protocol": "openai",
                        "authType": "bearer",
                        "baseUrl": t.v1_url,
                        "apiKey": t.api_key,
                        "model": t.default_model,
                        "models": models,
                    }),
                );
            }
            other => return Err(format!("不支持的动态注入项: {other}")),
        }
    }
    Ok(())
}

fn render_value(value: &Value, t: &Templates<'_>) -> Value {
    match value {
        Value::String(s) => Value::String(render(s, t)),
        Value::Array(a) => Value::Array(a.iter().map(|v| render_value(v, t)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| (render(k, t), render_value(v, t)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// 读取 Codex 官方模型缓存（`~/.codex/models_cache*.json`）里的模型条目，合并进模型目录，
/// 让主模型仍可在官方 GPT 模型之间选择。文件不存在时只发布池内路由别名。
fn load_codex_official_models(codex_dir: &Path) -> Vec<Value> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let primary = codex_dir.join("models_cache.json");
    if primary.is_file() {
        candidates.push(primary);
    }
    if let Ok(rd) = fs::read_dir(codex_dir) {
        let mut others: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().and_then(|s| s.to_str()) == Some("json")
                    && p.file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.starts_with("models_cache"))
                    && !candidates.contains(p)
            })
            .collect();
        others.sort();
        candidates.extend(others);
    }
    for path in candidates {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let arr = v
            .get("models")
            .and_then(|m| m.as_array())
            .or_else(|| v.as_array());
        if let Some(arr) = arr {
            let entries: Vec<Value> = arr
                .iter()
                .filter(|m| m.get("slug").and_then(|s| s.as_str()).is_some())
                .cloned()
                .collect();
            if !entries.is_empty() {
                return entries;
            }
        }
    }
    Vec::new()
}

fn reasoning_level_description(effort: &str) -> &'static str {
    match effort {
        "none" => "Disable Thinking",
        "minimal" => "Minimal reasoning",
        "low" => "Fast responses with lighter reasoning",
        "medium" => "Balances speed and reasoning depth for everyday tasks",
        "high" => "Greater reasoning depth for complex problems",
        "xhigh" => "Extra high reasoning depth for complex problems",
        "max" => "Maximum reasoning depth for the hardest problems",
        "ultra" => "Ultra reasoning depth",
        _ => "Reasoning",
    }
}

fn tierbend_catalog_entry(
    slug: &str,
    index: usize,
    context_window: u64,
    levels: &[String],
) -> Value {
    // 档位联动上游原生声明：有声明时只发布声明的档位（按 canonical 从低到高），
    // 默认档优先保留 high，其次取最高档；未声明时回退 low/high/max 兼容旧目录。
    let (supported_levels, default_level) = if levels.is_empty() {
        (
            vec![
                json!({"description": reasoning_level_description("low"), "effort": "low"}),
                json!({"description": reasoning_level_description("high"), "effort": "high"}),
                json!({"description": reasoning_level_description("max"), "effort": "max"}),
            ],
            "high",
        )
    } else {
        let entries = levels
            .iter()
            .map(|level| json!({"description": reasoning_level_description(level), "effort": level}))
            .collect::<Vec<_>>();
        let default = if levels.iter().any(|l| l == "high") {
            "high"
        } else {
            levels.last().map(String::as_str).unwrap_or("high")
        };
        (entries, default)
    };
    json!({
        "additional_speed_tiers": [],
        "auto_compact_token_limit": null,
        "availability_nux": null,
        "base_instructions": "You are Codex, a coding agent. You and the user share the same workspace and collaborate to achieve the user's goals.",
        "comp_hash": "tierbend",
        "context_window": context_window,
        "default_reasoning_level": default_level,
        "default_reasoning_summary": "none",
        "description": format!("Tierbend 池内模型 · {slug}"),
        "display_name": slug,
        "effective_context_window_percent": 95,
        "experimental_supported_tools": [],
        "input_modalities": ["text"],
        "max_context_window": context_window,
        "multi_agent_version": "v1",
        "priority": index as u64 + 1,
        "service_tiers": [],
        "shell_type": "shell_command",
        "slug": slug,
        "support_verbosity": false,
        "supported_in_api": true,
        "supported_reasoning_levels": supported_levels,
        "supports_image_detail_original": false,
        "supports_parallel_tool_calls": false,
        "supports_reasoning_summaries": true,
        "supports_search_tool": false,
        "truncation_policy": {"limit": 10000, "mode": "bytes"},
        "upgrade": null,
        "visibility": "list"
    })
}

/// 生成 Codex 可读的模型目录（`model_catalog_json`）：合并官方缓存模型（主模型保持
/// ChatGPT 官方登录并经本机网关转发）与当前聚合的池内路由别名（子智能体可选）。
/// 所有行使用经典子智能体工具（`multi_agent_version: "v1"`），避免跨供应商任务加密不兼容。
fn build_codex_catalog_value(
    models: &[String],
    default_model: &str,
    context_window: u64,
    reasoning_levels_by_model: &[(String, Vec<String>)],
    official: &[Value],
) -> Result<Value, String> {
    if models.is_empty() {
        return Err("池子还没有模型路由，无法生成 Codex 模型目录".into());
    }
    let mut entries: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut official_sorted: Vec<Value> = official.to_vec();
    official_sorted.sort_by_key(|m| {
        m.get("priority")
            .and_then(|p| p.as_i64())
            .unwrap_or(i64::MAX)
    });
    for mut m in official_sorted {
        let Some(slug) = m.get("slug").and_then(|s| s.as_str()).map(str::to_string) else {
            continue;
        };
        if models.iter().any(|r| r == &slug) {
            continue;
        }
        if !seen.insert(slug) {
            continue;
        }
        if let Some(obj) = m.as_object_mut() {
            obj.insert("multi_agent_version".into(), json!("v1"));
        }
        entries.push(m);
    }
    let mut ordered: Vec<&String> = models.iter().collect();
    if let Some(pos) = ordered.iter().position(|m| m.as_str() == default_model) {
        let item = ordered.remove(pos);
        ordered.insert(0, item);
    }
    for slug in ordered {
        if !seen.insert(slug.clone()) {
            continue;
        }
        let levels = reasoning_levels_by_model
            .iter()
            .find(|(model, _)| model == slug)
            .map(|(_, levels)| levels.as_slice())
            .unwrap_or(&[]);
        entries.push(tierbend_catalog_entry(
            slug,
            entries.len(),
            context_window,
            levels,
        ));
    }
    for (index, entry) in entries.iter_mut().enumerate() {
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("priority".into(), json!(index + 1));
        }
    }
    Ok(json!({ "models": entries }))
}

fn build_codex_model_catalog(
    models: &[String],
    default_model: &str,
    context_window: u64,
    reasoning_levels_by_model: &[(String, Vec<String>)],
    official: &[Value],
) -> Result<String, String> {
    serde_json::to_string_pretty(&build_codex_catalog_value(
        models,
        default_model,
        context_window,
        reasoning_levels_by_model,
        official,
    )?)
    .map_err(|e| format!("生成 Codex 模型目录失败: {e}"))
}

fn patch_content(
    format: &str,
    current: &str,
    target: &InjectTarget,
    t: &Templates<'_>,
) -> Result<String, String> {
    match format.to_lowercase().as_str() {
        "json" | "json5" | "yaml" => {
            let mut doc: Value = if current.trim().is_empty() {
                json!({})
            } else {
                match format.to_lowercase().as_str() {
                    "json" => serde_json::from_str(current).map_err(|e| {
                        format!(
                            "{} 不是合法 JSON，无法注入（避免破坏已有配置）: {e}",
                            target.path
                        )
                    })?,
                    "json5" => json5::from_str(current).map_err(|e| {
                        format!(
                            "{} 不是合法 JSON5/JSONC，无法注入（避免破坏已有配置）: {e}",
                            target.path
                        )
                    })?,
                    _ => {
                        let yaml: serde_yaml::Value = serde_yaml::from_str(current).map_err(|e| {
                            format!(
                                "{} 不是合法 YAML，无法注入（避免破坏已有配置）: {e}",
                                target.path
                            )
                        })?;
                        serde_json::to_value(yaml).map_err(|e| e.to_string())?
                    }
                }
            };
            if !doc.is_object() {
                return Err(format!("{} 顶层不是 JSON/YAML 对象", target.path));
            }
            apply_json_target(&mut doc, target, t)?;
            if format.eq_ignore_ascii_case("yaml") {
                serde_yaml::to_string(&doc).map_err(|e| e.to_string())
            } else {
                serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())
            }
        }
        "dsh" => {
            let mut doc: Value = if current.trim().is_empty() {
                json!([])
            } else {
                let yaml: serde_yaml::Value = serde_yaml::from_str(current).map_err(|e| {
                    format!(
                        "{} 不是合法 YAML，无法注入（避免破坏已有配置）: {e}",
                        target.path
                    )
                })?;
                serde_json::to_value(yaml).map_err(|e| e.to_string())?
            };
            if doc.is_null() {
                doc = json!([]);
            }
            let entries = doc.as_array_mut().ok_or_else(|| {
                format!("{} 顶层不是 DeepSeek Harness 插件序列", target.path)
            })?;
            let mut entry = entries
                .iter()
                .find(|e| e.get("id").and_then(|v| v.as_str()) == Some("llm-pi-ai"))
                .cloned()
                .unwrap_or_else(|| json!({"id": "llm-pi-ai", "config": {"providers": {}}}));
            if !entry.is_object() {
                entry = json!({"id": "llm-pi-ai", "config": {"providers": {}}});
            }
            let obj = entry.as_object_mut().unwrap();
            let config = obj.entry("config".to_string()).or_insert_with(|| json!({}));
            if !config.is_object() {
                *config = json!({});
            }
            let config_obj = config.as_object_mut().unwrap();
            let providers = config_obj
                .entry("providers".to_string())
                .or_insert_with(|| json!({}));
            if !providers.is_object() {
                *providers = json!({});
            }
            let models: Vec<Value> = json_model_ids(t)
                .into_iter()
                .map(|id| {
                    let mut m = json!({"id": id, "name": id, "contextWindow": t.context_window});
                    let levels = model_reasoning_levels(t, &id);
                    if !levels.is_empty() {
                        let mut efforts = Map::new();
                        for level in levels {
                            if level == "none" {
                                efforts.insert("off".into(), Value::Null);
                            } else {
                                efforts.insert(level.clone(), json!(level));
                            }
                        }
                        if !efforts.is_empty() {
                            m["reasoningEfforts"] = Value::Object(efforts);
                        }
                    }
                    m
                })
                .collect();
            if models.is_empty() {
                return Err("当前聚合没有模型路由，无法写入 DeepSeek Harness 模型".into());
            }
            providers.as_object_mut().unwrap().insert(
                "tierbend".into(),
                json!({
                    "displayName": "Tierbend",
                    "api": "openai-completions",
                    "baseURL": t.v1_url,
                    "apiKey": t.api_key,
                    "models": models,
                }),
            );
            entries.retain(|e| e.get("id").and_then(|v| v.as_str()) != Some("llm-pi-ai"));
            entries.push(entry);
            serde_yaml::to_string(&doc).map_err(|e| e.to_string())
        }
        "toml" => {
            let mut doc: DocumentMut = if current.trim().is_empty() {
                DocumentMut::new()
            } else {
                current.parse::<DocumentMut>().map_err(|e| {
                    format!(
                        "{} 不是合法 TOML，无法注入（避免破坏已有配置）: {e}",
                        target.path
                    )
                })?
            };
            for path in &target.unset {
                remove_toml_path(&mut doc, path);
            }
            for rule in &target.cleanup {
                remove_toml_path_if_match(&mut doc, rule, t);
            }
            for (path, value) in &target.set {
                set_toml_path(&mut doc, path, render_value(value, t))?;
            }
            for inject in &target.inject {
                match inject.as_str() {
                    "grok_provider" => {
                        let ids = json_model_ids(t);
                        if ids.is_empty() {
                            return Err("当前聚合没有模型路由，无法写入 Grok Build 模型".into());
                        }
                        let mut model_tbl = Table::new();
                        for alias in ids {
                            let mut entry = Table::new();
                            entry.insert("model", Item::Value(TomlValue::from(alias.as_str())));
                            entry.insert("base_url", Item::Value(TomlValue::from(t.v1_url)));
                            entry.insert("name", Item::Value(TomlValue::from("Tierbend")));
                            entry.insert("api_key", Item::Value(TomlValue::from(t.api_key)));
                            entry.insert("api_backend", Item::Value(TomlValue::from("responses")));
                            entry.insert(
                                "context_window",
                                Item::Value(TomlValue::from(t.context_window as i64)),
                            );
                            model_tbl.insert(alias.as_str(), Item::Table(entry));
                        }
                        doc.as_table_mut().insert("model", Item::Table(model_tbl));
                        set_toml_path(&mut doc, "models.default", json!(t.default_model))?;
                    }
                    "kimi_provider" => {
                        let ids = json_model_ids(t);
                        if ids.is_empty() {
                            return Err("当前聚合没有模型路由，无法写入 Kimi Code 模型".into());
                        }
                        let root = doc.as_table_mut();
                        let providers = root
                            .entry("providers")
                            .or_insert_with(|| Item::Table(Table::new()));
                        let providers_tbl = providers
                            .as_table_mut()
                            .ok_or_else(|| format!("{} 的 providers 不是 TOML 表", target.path))?;
                        let mut provider = Table::new();
                        provider.insert("type", Item::Value(TomlValue::from("openai")));
                        provider.insert("base_url", Item::Value(TomlValue::from(t.v1_url)));
                        provider.insert("api_key", Item::Value(TomlValue::from(t.api_key)));
                        providers_tbl.insert("tierbend", Item::Table(provider));

                        let models_item = root
                            .entry("models")
                            .or_insert_with(|| Item::Table(Table::new()));
                        let models_tbl = models_item
                            .as_table_mut()
                            .ok_or_else(|| format!("{} 的 models 不是 TOML 表", target.path))?;
                        let mut stale: Vec<String> = Vec::new();
                        for (key, item) in models_tbl.iter() {
                            if item
                                .get("provider")
                                .and_then(|v| v.as_str())
                                == Some("tierbend")
                            {
                                stale.push(key.to_string());
                            }
                        }
                        for key in stale {
                            models_tbl.remove(&key);
                        }
                        for alias in &ids {
                            let mut entry = Table::new();
                            entry.insert("provider", Item::Value(TomlValue::from("tierbend")));
                            entry.insert("model", Item::Value(TomlValue::from(alias.as_str())));
                            entry.insert(
                                "max_context_size",
                                Item::Value(TomlValue::from(t.context_window as i64)),
                            );
                            let levels = model_reasoning_levels(t, alias);
                            if !levels.is_empty() {
                                let mut efforts = toml_edit::Array::new();
                                for level in levels {
                                    efforts.push(level.as_str());
                                }
                                entry.insert(
                                    "support_efforts",
                                    Item::Value(TomlValue::Array(efforts)),
                                );
                                if let Some(default) = model_default_reasoning(t, alias) {
                                    entry.insert(
                                        "default_effort",
                                        Item::Value(TomlValue::from(default.as_str())),
                                    );
                                }
                            }
                            models_tbl.insert(alias.as_str(), Item::Table(entry));
                        }
                        let needs_default = doc
                            .get("default_model")
                            .and_then(|item| item.as_str())
                            .map(str::trim)
                            .unwrap_or("")
                            .is_empty();
                        if needs_default {
                            let first = ids[0].clone();
                            set_toml_path(&mut doc, "default_model", json!(first))?;
                        }
                    }
                    other => return Err(format!("不支持的 TOML 动态注入项: {other}")),
                }
            }
            Ok(doc.to_string())
        }
        "codex_catalog" => build_codex_model_catalog(
            t.route_models,
            t.default_model,
            t.context_window,
            t.reasoning_levels_by_model,
            t.official_models,
        ),
        "env" => {
            let mut lines: Vec<String> = current.lines().map(|s| s.to_string()).collect();
            let mut updates: BTreeMap<String, String> = BTreeMap::new();
            for (k, v) in &target.set {
                let sv = match render_value(v, t) {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                updates.insert(k.clone(), sv);
            }
            for line in lines.iter_mut() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
                if let Some((k, _)) = body.split_once('=') {
                    let k = k.trim();
                    if let Some(v) = updates.remove(k) {
                        *line = format!("{k}={v}");
                    }
                }
            }
            for (k, v) in updates {
                lines.push(format!("{k}={v}"));
            }
            Ok(lines.join("\n") + "\n")
        }
        other => Err(format!("不支持的注入格式: {other}")),
    }
}

fn set_json_path(root: &mut Value, path: &str, value: Value) -> Result<(), String> {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err("空的 JSON 路径".into());
    }
    let mut cur = root;
    for part in &parts[..parts.len() - 1] {
        if !cur.is_object() {
            return Err(format!("路径 {path} 的上级不是对象"));
        }
        let obj = cur.as_object_mut().unwrap();
        let entry = obj.entry((*part).to_string()).or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        cur = entry;
    }
    let obj = cur
        .as_object_mut()
        .ok_or_else(|| format!("路径 {path} 的上级不是对象"))?;
    obj.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

fn ensure_json_array<'a>(root: &'a mut Value, path: &str) -> Result<&'a mut Vec<Value>, String> {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err("空的数组路径".into());
    }
    let mut cur = root;
    for part in &parts[..parts.len() - 1] {
        if !cur.is_object() {
            return Err(format!("路径 {path} 的上级不是对象"));
        }
        let obj = cur.as_object_mut().unwrap();
        let entry = obj.entry((*part).to_string()).or_insert_with(|| json!([]));
        cur = entry;
    }
    let obj = cur
        .as_object_mut()
        .ok_or_else(|| format!("路径 {path} 的上级不是对象"))?;
    let key = parts[parts.len() - 1];
    let entry = obj.entry(key.to_string()).or_insert_with(|| json!([]));
    if !entry.is_array() {
        *entry = json!([]);
    }
    Ok(entry.as_array_mut().unwrap())
}

fn json_to_toml(value: &Value) -> Result<TomlValue, String> {
    match value {
        Value::String(s) => Ok(TomlValue::from(s.as_str())),
        Value::Bool(b) => Ok(TomlValue::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(TomlValue::from(i))
            } else if let Some(f) = n.as_f64() {
                Ok(TomlValue::from(f))
            } else {
                Err("不支持的 TOML 数字".into())
            }
        }
        Value::Array(a) => {
            let mut arr = toml_edit::Array::new();
            for v in a {
                arr.push(json_to_toml(v)?);
            }
            Ok(TomlValue::Array(arr))
        }
        _ => Err("不支持写入 TOML 的嵌套值类型".into()),
    }
}

fn value_matches_cleanup(value: &str, prefix: Option<&str>, suffix: Option<&str>) -> bool {
    let has_rule = prefix.is_some() || suffix.is_some();
    if !has_rule {
        return true;
    }
    if let Some(p) = prefix {
        let p = p.trim_end_matches('/');
        if !p.is_empty() && (value == p || value.starts_with(&format!("{p}/"))) {
            return true;
        }
    }
    if let Some(suf) = suffix {
        if !suf.is_empty() && value.ends_with(suf) {
            return true;
        }
    }
    false
}

fn remove_json_path_if_match(root: &mut Value, rule: &CleanupRule, t: &Templates<'_>) {
    let prefix = rule.prefix.as_deref().map(|v| render(v, t));
    let suffix = rule.suffix.as_deref().map(|v| render(v, t));
    let cur = {
        let parts: Vec<&str> = rule.path.split('.').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            None
        } else {
            let mut node = Some(&*root);
            for part in &parts[..parts.len() - 1] {
                node = node.and_then(|n| n.get(*part));
            }
            node.and_then(|n| n.get(parts[parts.len() - 1]))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        }
    };
    if let Some(cur) = cur {
        if value_matches_cleanup(&cur, prefix.as_deref(), suffix.as_deref()) {
            remove_json_path(root, &rule.path);
        }
    }
}

fn toml_string_at(doc: &DocumentMut, path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut table: &Table = doc.as_table();
    for part in &parts[..parts.len() - 1] {
        table = table.get(part)?.as_table()?;
    }
    table
        .get(parts[parts.len() - 1])?
        .as_str()
        .map(str::to_string)
}

fn remove_toml_path_if_match(doc: &mut DocumentMut, rule: &CleanupRule, t: &Templates<'_>) {
    let prefix = rule.prefix.as_deref().map(|v| render(v, t));
    let suffix = rule.suffix.as_deref().map(|v| render(v, t));
    if let Some(cur) = toml_string_at(doc, &rule.path) {
        if value_matches_cleanup(&cur, prefix.as_deref(), suffix.as_deref()) {
            remove_toml_path(doc, &rule.path);
        }
    }
}

fn json_get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut node = root;
    for part in parts {
        node = node.get(part)?;
    }
    Some(node)
}

fn remove_json_path(root: &mut Value, path: &str) {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    let mut cur = root;
    for part in &parts[..parts.len() - 1] {
        let Some(obj) = cur.as_object_mut() else {
            return;
        };
        let Some(next) = obj.get_mut(*part) else {
            return;
        };
        cur = next;
    }
    if let Some(obj) = cur.as_object_mut() {
        obj.remove(parts[parts.len() - 1]);
    }
}

fn remove_toml_table_key(table: &mut Table, parts: &[&str]) {
    if parts.is_empty() {
        return;
    }
    if parts.len() == 1 {
        table.remove(parts[0]);
        return;
    }
    if let Some(item) = table.get_mut(parts[0]) {
        if let Some(child) = item.as_table_mut() {
            remove_toml_table_key(child, &parts[1..]);
            if child.is_empty() {
                table.remove(parts[0]);
            }
        }
    }
}

fn remove_toml_path(doc: &mut DocumentMut, path: &str) {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    remove_toml_table_key(doc.as_table_mut(), &parts);
}

fn set_toml_path(doc: &mut DocumentMut, path: &str, value: Value) -> Result<(), String> {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err("空的 TOML 路径".into());
    }
    let tv = json_to_toml(&value)?;
    let root = doc.as_table_mut();
    let mut cur: &mut Table = root;
    for part in &parts[..parts.len() - 1] {
        if !cur.contains_key(part) {
            let mut t = Table::new();
            t.set_implicit(true);
            cur.insert(part, Item::Table(t));
        }
        let item = cur.get_mut(part).unwrap();
        match item {
            Item::Table(t) => cur = t,
            Item::Value(v) => {
                if let Some(inline) = v.as_inline_table() {
                    let mut t = inline.clone().into_table();
                    t.set_implicit(false);
                    *item = Item::Table(t);
                    cur = item.as_table_mut().unwrap();
                } else {
                    return Err(format!("TOML 路径 {path} 的 {part} 不是表"));
                }
            }
            _ => return Err(format!("TOML 路径 {path} 的 {part} 不是表")),
        }
    }
    cur.insert(parts[parts.len() - 1], Item::Value(tv));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_set_nested_and_append_unique() {
        let target = InjectTarget {
            path: "settings.json".into(),
            path_candidates: vec![],
            format: "json".into(),
            set: serde_json::from_value(json!({"env.ANTHROPIC_BASE_URL":"{root_url}"})).unwrap(),
            append_unique: vec![AppendUnique {
                path: "entries".into(),
                id_key: "id".into(),
                item: json!({"id":"tierbend","name":"Tierbend"}),
            }],
            unset: vec![],
            unset_when_empty: vec![],
            cleanup: vec![],
            inject: vec![],
        };
        let t = Templates {
            root_url: "http://127.0.0.1:15723",
            v1_url: "http://127.0.0.1:15723/v1",
            base_url: "http://127.0.0.1:15723",
            api_key: "k",
            default_model: "m",
            haiku_model: "m",
            sonnet_model: "m",
            opus_model: "m",
            fable_model: "m",
            claude_code_model: "claude-haiku-5-5[1m]",
            claude_code_haiku: "claude-haiku-5-5[1m]",
            claude_code_sonnet: "claude-sonnet-5[1m]",
            claude_code_opus: "claude-opus-5[1m]",
            claude_code_fable: "claude-fable-5[1m]",
            claude_code_subagent: "claude-haiku-5-5[1m]",
            claude_code_subagent_force: "1",
            claude_slots: &[],
            claude_desktop_official_ids: &[],
            claude_subagent_model: "",
            claude_pool_models: &[],
            claude_desktop_models: &[],
            route_models: &[],
            reasoning_levels_by_model: &[],
            reasoning_default_by_model: &[],
            official_models: &[],
            catalog_path: "",
            context_window: DEFAULT_CONTEXT_WINDOW,
            max_output_tokens: MAX_OUTPUT_TOKENS,
        };
        let first = patch_content("json", r#"{"env":{"KEEP":"1"},"entries":[{"id":"other"}]}"#, &target, &t).unwrap();
        let v: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(v["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:15723");
        assert_eq!(v["env"]["KEEP"], "1");
        assert_eq!(v["entries"].as_array().unwrap().len(), 2);
        let again = patch_content("json", &first, &target, &t).unwrap();
        let v2: Value = serde_json::from_str(&again).unwrap();
        assert_eq!(v2["entries"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn codex_catalog_lists_all_routes_as_visible_models() {
        let target = InjectTarget {
            path: "tierbend-model-catalog.json".into(),
            path_candidates: vec![],
            format: "codex_catalog".into(),
            set: Map::new(),
            append_unique: vec![],
            unset: vec![],
            unset_when_empty: vec![],
            cleanup: vec![],
            inject: vec![],
        };
        let routes = vec!["deepseek-v4.1-flash".to_string(), "gpt-5.1".to_string(), "glm-4.6".to_string()];
        let t = Templates {
            root_url: "http://127.0.0.1:15723",
            v1_url: "http://127.0.0.1:15723/v1",
            base_url: "http://127.0.0.1:15723/v1",
            api_key: "sk-test",
            default_model: "deepseek-v4.1-flash",
            haiku_model: "deepseek-v4.1-flash",
            sonnet_model: "deepseek-v4.1-flash",
            opus_model: "deepseek-v4.1-flash",
            fable_model: "deepseek-v4.1-flash",
            claude_code_model: "claude-haiku-5-5[1m]",
            claude_code_haiku: "claude-haiku-5-5[1m]",
            claude_code_sonnet: "claude-sonnet-5[1m]",
            claude_code_opus: "claude-opus-5[1m]",
            claude_code_fable: "claude-fable-5[1m]",
            claude_code_subagent: "claude-haiku-5-5[1m]",
            claude_code_subagent_force: "1",
            claude_slots: &[],
            claude_desktop_official_ids: &[],
            claude_subagent_model: "",
            claude_pool_models: &[],
            claude_desktop_models: &[],
            route_models: &routes,
            reasoning_levels_by_model: &[],
            reasoning_default_by_model: &[],
            official_models: &[],
            catalog_path: "/tmp/tierbend-model-catalog.json",
            context_window: DEFAULT_CONTEXT_WINDOW,
            max_output_tokens: MAX_OUTPUT_TOKENS,
        };
        let out = patch_content("codex_catalog", "", &target, &t).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let models = v["models"].as_array().unwrap();
        assert_eq!(models.len(), 3);
        let slugs: Vec<&str> = models.iter().map(|m| m["slug"].as_str().unwrap()).collect();
        assert_eq!(slugs, vec!["deepseek-v4.1-flash", "gpt-5.1", "glm-4.6"]);
        for m in models {
            assert_eq!(m["visibility"], "list");
            assert_eq!(m["context_window"], 1_000_000);
            assert_eq!(m["max_context_window"], 1_000_000);
            assert!(m["base_instructions"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(m["supports_reasoning_summaries"].as_bool().unwrap_or(false));
            assert!(m["supports_parallel_tool_calls"].as_bool().is_some());
        }
        // 幂等生成
        assert_eq!(out, patch_content("codex_catalog", &out, &target, &t).unwrap());
    }

    #[test]
    fn toml_set_creates_provider_table() {
        let target = InjectTarget {
            path: "config.toml".into(),
            path_candidates: vec![],
            format: "toml".into(),
            set: serde_json::from_value(json!({
                "model_provider": "tierbend",
                "model": "{default_model}",
                "model_providers.tierbend.base_url": "{v1_url}",
                "model_providers.tierbend.wire_api": "responses",
                "model_providers.tierbend.experimental_bearer_token": "{api_key}"
            }))
            .unwrap(),
            append_unique: vec![],
            unset: vec![],
            unset_when_empty: vec![],
            cleanup: vec![],
            inject: vec![],
        };
        let t = Templates {
            root_url: "http://127.0.0.1:15723",
            v1_url: "http://127.0.0.1:15723/v1",
            base_url: "http://127.0.0.1:15723/v1",
            api_key: "sk-test",
            default_model: "deepseek-v4.1-flash",
            haiku_model: "deepseek-v4.1-flash",
            sonnet_model: "deepseek-v4.1-flash",
            opus_model: "deepseek-v4.1-flash",
            fable_model: "deepseek-v4.1-flash",
            claude_code_model: "claude-haiku-5-5[1m]",
            claude_code_haiku: "claude-haiku-5-5[1m]",
            claude_code_sonnet: "claude-sonnet-5[1m]",
            claude_code_opus: "claude-opus-5[1m]",
            claude_code_fable: "claude-fable-5[1m]",
            claude_code_subagent: "claude-haiku-5-5[1m]",
            claude_code_subagent_force: "1",
            claude_slots: &[],
            claude_desktop_official_ids: &[],
            claude_subagent_model: "",
            claude_pool_models: &[],
            claude_desktop_models: &[],
            route_models: &["deepseek-v4.1-flash".to_string(), "gpt-5.1".to_string()],
            reasoning_levels_by_model: &[],
            reasoning_default_by_model: &[],
            official_models: &[],
            catalog_path: "C:/Users/x/.codex/tierbend-model-catalog.json",
            context_window: DEFAULT_CONTEXT_WINDOW,
            max_output_tokens: MAX_OUTPUT_TOKENS,
        };
        let out = patch_content("toml", "approval_policy = \"on-request\"\n", &target, &t).unwrap();
        assert!(out.contains("model_provider = \"tierbend\""), "{out}");
        assert!(out.contains("[model_providers.tierbend]"), "{out}");
        assert!(out.contains("base_url = \"http://127.0.0.1:15723/v1\""), "{out}");
        assert!(out.contains("approval_policy"), "{out}");
        // 幂等
        let out2 = patch_content("toml", &out, &target, &t).unwrap();
        assert_eq!(out2.matches("[model_providers.tierbend]").count(), 1, "{out2}");
    }
    #[test]
    fn cleanup_rules_only_remove_matching_legacy_values() {
        let target = InjectTarget {
            path: "config.toml".into(),
            path_candidates: vec![],
            format: "toml".into(),
            set: Map::new(),
            append_unique: vec![],
            unset: vec![],
            unset_when_empty: vec![],
            cleanup: vec![
                CleanupRule {
                    path: "openai_base_url".into(),
                    prefix: Some("{root_url}".into()),
                    suffix: None,
                },
                CleanupRule {
                    path: "model_catalog_json".into(),
                    prefix: None,
                    suffix: Some("tierbend-model-catalog.json".into()),
                },
            ],
            inject: vec![],
        };
        let routes: Vec<String> = vec![];
        let t = Templates {
            root_url: "http://127.0.0.1:15723",
            v1_url: "http://127.0.0.1:15723/v1",
            base_url: "http://127.0.0.1:15723/v1",
            api_key: "sk-test",
            default_model: "m",
            haiku_model: "m",
            sonnet_model: "m",
            opus_model: "m",
            fable_model: "m",
            claude_code_model: "claude-haiku-5-5[1m]",
            claude_code_haiku: "claude-haiku-5-5[1m]",
            claude_code_sonnet: "claude-sonnet-5[1m]",
            claude_code_opus: "claude-opus-5[1m]",
            claude_code_fable: "claude-fable-5[1m]",
            claude_code_subagent: "claude-haiku-5-5[1m]",
            claude_code_subagent_force: "1",
            claude_slots: &[],
            claude_desktop_official_ids: &[],
            claude_subagent_model: "",
            claude_pool_models: &[],
            claude_desktop_models: &[],
            route_models: &routes,
            reasoning_levels_by_model: &[],
            reasoning_default_by_model: &[],
            official_models: &[],
            catalog_path: "/tmp/tierbend-model-catalog.json",
            context_window: DEFAULT_CONTEXT_WINDOW,
            max_output_tokens: MAX_OUTPUT_TOKENS,
        };
        let legacy = concat!(
            "openai_base_url = \"http://127.0.0.1:15723/v1\"\n",
            "model_catalog_json = \"C:/Users/x/.codex/tierbend-model-catalog.json\"
"
        );
        let out = patch_content("toml", legacy, &target, &t).unwrap();
        assert!(!out.contains("openai_base_url"), "{out}");
        assert!(!out.contains("model_catalog_json"), "{out}");
        let custom = "openai_base_url = \"https://example.com/v1\"\nmodel_catalog_json = \"/tmp/my-catalog.json\"\n";
        let out = patch_content("toml", custom, &target, &t).unwrap();
        assert!(out.contains("https://example.com/v1"), "{out}");
        assert!(out.contains("/tmp/my-catalog.json"), "{out}");
    }


    #[test]
    fn claude_official_models_follow_new_versions_and_legacy_requests_resolve() {
        // 默认值（无覆盖、无候选）：Code 侧点版本，Desktop 侧代际 route
        assert_eq!(claude_code_model_alias_for("sonnet", "claude-sonnet-5-5"), "claude-sonnet-5-5[1m]");
        assert_eq!(claude_desktop_model_id_for("x", "sonnet", "claude-sonnet-5-5"), "claude-sonnet-5");
        assert_eq!(claude_desktop_model_id_for("x", "haiku", "claude-haiku-5-5"), "claude-haiku-5-5");
        // 聚合里加入更新一代官方模型时，发布别名自动跟随（不再写死旧版本）
        let candidates = vec![
            "deepseek-v4.1-flash".to_string(),
            "claude-sonnet-5-5".to_string(),
            "claude-opus-6-0".to_string(),
            "claude-sonnet-6-1[1m]".to_string(),
        ];
        let overrides = std::collections::HashMap::new();
        assert_eq!(
            resolve_claude_official_model("sonnet", &overrides, &candidates, false),
            "claude-sonnet-6-1"
        );
        assert_eq!(
            resolve_claude_official_model("opus", &overrides, &candidates, false),
            "claude-opus-6-0"
        );
        // 显式覆盖优先
        let mut ov = std::collections::HashMap::new();
        ov.insert("haiku".to_string(), "claude-haiku-6-0".to_string());
        assert_eq!(
            resolve_claude_official_model("haiku", &ov, &candidates, false),
            "claude-haiku-6-0"
        );
        // 旧代际/带日期/harness 注入前缀的请求按角色归类，映射回对应槽位而非 404
        for id in [
            "claude-3-5-sonnet-20241022",
            "claude-sonnet-4-5-20250929",
            "anthropic/claude-sonnet-5-5[1m]",
            "claude-sonnet-6-1",
        ] {
            assert_eq!(crate::server::claude_route_role(id), Some("sonnet"), "{id}");
        }
        assert_eq!(crate::server::claude_route_role("claude-haiku-4-5-20251001"), Some("haiku"));
        assert_eq!(crate::server::claude_route_role("claude-opus-6-0"), Some("opus"));
        assert_eq!(crate::server::claude_route_role("claude-fable-5-2"), Some("fable"));
        assert_eq!(crate::server::claude_route_role("claude-mythos-5"), None);
        assert_eq!(crate::server::claude_route_role("deepseek-v4.1-flash"), None);
    }
}
