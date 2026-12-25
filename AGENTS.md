# Tierbend 项目地图与记忆

> 唯一权威入口：本文件。`CLAUDE.md` 只做项目级入口并 `@AGENTS.md`。
> 最近核对于：2026-12-25（v0.3.44，Claude Code 子 Agent 模型别名注入）。

## 1. 一句话定位

Tierbend 是本地多厂商、多账号 API 聚合池：对外暴露一个 `/v1`，内部按并发、限速、亲和、压缩与套餐额度把请求调度到真实供应商账号，并附带内嵌 Web 控制台与 Tauri 桌面外壳。

## 2. 先看地图，再动文件

- 开工前只读本文件（项目地图；必要时对应模块那一张分图）。读地图的产出即**本轮最大读取范围**（本轮要读/改的文件清单），它是上限，**读取不得超出该范围**，最晚读完该范围即开工执行；范围本身 **≤10 份文件**。
- 确需扩大阅读：在范围外**再加 ≤10 份**，**累计 ≤20 份文件**，并说明越界原因。
- 超过 20 份**必须向用户申请**，按用户决定是否扩大；原则上避免走到这一步。地图是索引/边界，不是阅读清单；范围定死才有边界，超限申请防止阅读面失控。
- 修改前先按下面的路由表定位到最小文件集合；不要先全仓扫描，也不要扫描 `target/`、`dist/`、`.git/` 或历史副本。
- 先读目标模块顶部 `//!` 注释和本文件对应行，再读最小必要代码；改完只跑该域测试，跨模块或发版前再跑全量。
- 纯文档/地图维护不跑全量测试；只改局部代码不跑无关域测试。
- 结构守卫测试在 `tests/structure.rs`：目录归属、嵌入式资源、文档链接、地图覆盖、旧路径回流都会由测试拦截。

| 我要改什么 | 先读哪些文件 | 先跑什么 |
|---|---|---|
| 协议翻译、Responses/Chat/Anthropic/SSE | `src/protocol/translate.rs`、`src/protocol/mod.rs` | `cargo test --no-default-features --test protocol_flow` |
| 上游请求、模型拉取 | `src/protocol/upstream.rs`、`src/protocol/model_fetch.rs` | `--test protocol_flow` / `--lib protocol::model_fetch` |
| 调度、并发、亲和、冷却、额度评分 | `src/scheduling/runtime.rs`、`src/scheduling/mod.rs` | `--test scheduling_pool` / `--lib scheduling::runtime` |
| 实时套餐额度 / 官方额度 | `src/scheduling/quota_live.rs`、`src/scheduling/official_quota.rs` | `--test scheduling_pool` / `--lib scheduling::quota_live` |
| Agent 接入与注入恢复 | `src/gateway/agents.rs`、`assets/agents/*.yaml` | `--test agents_flow` / `--lib gateway::agents` |
| HTTP 路由、管理 API、静态 UI | `src/gateway/server.rs`、`src/gateway/mod.rs` | `--test gateway_api` / `--test protocol_flow` |
| 用量/成本分析 | `src/gateway/analytics.rs` | `--test gateway_api` |
| 配置解析与校验 | `src/foundation/config.rs` | `--test gateway_api` / `--lib foundation::config` |
| 面板配置写回与热更新 | `src/foundation/config_edit.rs` | `--test gateway_api` |
| SQLite 持久化 | `src/foundation/store.rs` | `--test scheduling_pool` / `--test gateway_api` |
| 代理/直连网络状态机 | `src/foundation/network.rs` | `--test gateway_api` / `--lib foundation::network` |
| 界面语言 / 文案翻译 | `src/foundation/i18n.rs`、`web/i18n_en.json` | `--test gateway_api` / `--lib foundation::i18n` |
| Token 计量与成本 | `src/foundation/usage.rs` | `--test scheduling_pool` / `--lib foundation::usage` |
| 前端控制台 | `web/index.html`、`web/app.js`、`web/app.css`、`web/i18n_en.json` | 对应网关测试 + UI 手工/CDP 验证 |
| 桌面壳 / CLI 入口 | `src/main.rs`、`src/lib.rs`、`tauri.conf.json` | `cargo check --no-default-features --tests` |
| 打包与部署 | `scripts/build-desktop.ps1`、`scripts/build-docker.ps1`、`Dockerfile`、`docker-compose.yml`、`docker/` | 对应构建命令 |
| 对外说明与协作提示词 | `README.md`、`README.zh-CN.md`、`prompts/easyharness-tierbend*.md` | `cargo test --no-default-features --test structure` |

## 3. 目录职责

### 3.1 源码

| 路径 | 职责 | 主要入口 |
|---|---|---|
| `src/main.rs` | CLI 与桌面启动外壳 | `main`、`launch_desktop`、`resolve_desktop_config`、`run_headless`、`run_desktop` |
| `src/lib.rs` | 库入口与 crate 级兼容导出 | `foundation` / `protocol` / `scheduling` / `gateway` + `pub use` 兼容旧路径 |
| `src/foundation/mod.rs` | 基础设施域 | `config`、`config_edit`、`i18n`、`network`、`store`、`usage` |
| `src/foundation/config.rs` | YAML 配置解析、环境变量、校验、预设档位 | `Config`、`load` / `load_with_text`、`resolve_db_path` |
| `src/foundation/config_edit.rs` | 面板触发配置持久化（备份、先校验后热重载） | `save_provider`、`save_aggregation`、`delete_*`、`save_server_settings`、`save_pricing` |
| `src/foundation/i18n.rs` | 界面语言与后端翻译 | `resolve_language`、`translate`、`fmt`、`apply_config` |
| `src/foundation/network.rs` | 出站代理状态机与厂商路径选择 | `NetworkManager`、`effective_proxy_policy`、`candidates` |
| `src/foundation/store.rs` | SQLite 持久化 | `Store::open`、`record_request`、`stats_filtered`、额度样本/校准 |
| `src/foundation/usage.rs` | Token 用量规范与加权 | `TokenUsage`、`raw_cost`、`weighted_units` |
| `src/protocol/mod.rs` | 协议域 | `translate`、`upstream`、`model_fetch` |
| `src/protocol/translate.rs` | Responses/Chat/Anthropic 互译与流式改写 | `responses_to_chat`、`chat_to_responses`、`ChatStreamTranslator` |
| `src/protocol/upstream.rs` | 出站请求构造与限流读取 | `endpoint_url`、`build_headers`、`post` |
| `src/protocol/model_fetch.rs` | 上游模型列表解析 | `build_models_url_candidates`、`parse_models_response` |
| `src/scheduling/mod.rs` | 调度与额度域 | `runtime`、`quota_live`、`official_quota` |
| `src/scheduling/runtime.rs` | 账号池、并发、限速、亲和、冷却、三层调度 | `Pool::acquire`、`release`、`report_error_detailed`、`live_tier_scores` |
| `src/scheduling/quota_live.rs` | 实时套餐额度探测与缓存 | `parse_opencode_go_usage`、`refresh_if_stale`、`quota_history`、`quota_payload` |
| `src/scheduling/official_quota.rs` | 官方订阅额度查询 | `official_quota_payload`、`parse_claude_quota`、`parse_codex_quota` |
| `src/gateway/mod.rs` | 网关与接入域 | `server`、`agents`、`analytics` |
| `src/gateway/server.rs` | Axum 入站、管理 API、静态 UI、SSE/WS | `router`、`AppState`、`dispatch`、`stream_to_client`、`api_*` |
| `src/gateway/agents.rs` | 配置化 Agent 接入 | `AgentRuntime`、`adapters`、`cards`、`configure`、`preview`、`enable`、`disable` |
| `src/gateway/analytics.rs` | 用量/成本聚合 | `usage_payload` |

### 3.2 资源、前端与接口文档

| 路径 | 职责 |
|---|---|
| `web/index.html` `web/app.js` `web/app.css` `web/i18n_en.json` | 内嵌控制台及英文词典，`src/gateway/server.rs` 用 `include_str!` 内嵌 |
| `web/logos/` | 品牌与厂商 Logo，`src/gateway/server.rs` 的 `logo_asset` 内嵌服务；前端 `/logos/<file>` 引用 |
| `assets/config/default.yaml` | 首次运行生成的默认配置（`src/main.rs` 内嵌） |
| `assets/config/presets.yaml` | 供应商预设目录（`foundation/config.rs` 与 `gateway/server.rs` 内嵌） |
| `assets/agents/*.yaml` | 18 个 Agent 注入清单（`gateway/agents.rs` 内嵌；新增只改 YAML） |
| `assets/icons/` | 桌面/托盘打包图标（`tauri.conf.json`、`main.rs` 引用） |
| `assets/brand/Tierbend.png` | README 与图标的品牌源图 |
| `gen/schemas/` | Tauri 生成 schema |
| `prompts/` | Easyharness-Tierbend 中英文协作提示词 |
| `scripts/` | 桌面与 Docker 构建脚本 |
| `docker/` `Dockerfile` `docker-compose.yml` | 无头 Docker 部署包 |
| `README.md` `README.zh-CN.md` | 对外说明（互为语言链接） |

### 3.3 测试

| 路径 | 覆盖 | 数量 |
|---|---|---|
| `tests/common/mod.rs` | 共享假上游、配置工厂、临时目录、锁与环境守卫 | — |
| `tests/protocol_flow.rs` | 协议转换、WS、压缩、上游请求构造 | 18 |
| `tests/scheduling_pool.rs` | 调度、额度、错误分类、账号迁移 | 20 |
| `tests/agents_flow.rs` | Agent 注入/恢复、Claude Code / Claude Desktop 聚合模型 id、Codex/Claude 模型目录 | 12 |
| `tests/gateway_api.rs` | 管理 API、配置热更新、静态 UI、鉴权、分析、代理、Claude 官方直通 | 25 |
| `tests/structure.rs` | 目录归属、嵌入资源、文档链接、地图覆盖、旧路径回流 | 结构守卫 |
| `src/**/*.rs` 内 `#[cfg(test)]` | 各模块单元测试 | 71 |

## 4. 核心数据流

```
客户端 (Responses / Messages / Chat / WS)
  -> gateway/server.rs 入站解码 (zstd/gzip/deflate/br) + 协议识别 + aggregation 作用域 + 模型别名解析
  -> protocol/translate.rs 入站规范化 (Anthropic/Responses/Chat -> 内部 Responses 语义)
  -> scheduling/runtime.rs Pool::acquire (候选账号、三层百分比评分、软并发上限、RPM/TPM、冷却、亲和绑定)
  -> protocol/upstream.rs / foundation/network.rs 出站请求 (路径选择 direct/proxy/auto，重试与故障转移)
  -> protocol/translate.rs 出站协议转换 + gateway/server.rs SSE/WS 桥接与 usage 解析
  -> foundation/usage.rs / gateway/analytics.rs / foundation/store.rs 记录请求、尝试链、成本、额度样本与调度决策
```

关键机制：

- **调度策略**：`tiered`（默认，月度→周度→5小时三层，`score = 1 + time_progress - used_ratio`，6% 同步池，并发软上限溢出）、`progress`、`quota`、`least_busy`、`priority`、`round_robin`；`free_first`；`hard_floor`。
- **额度探测**：`scheduling/quota_live.rs` 热路径只读缓存；TTL/退避/预算；429 强制刷新；`/api/quota?refresh=1` 手动。
- **错误分类**：429 结合结构化 error code、`Retry-After` 与实时窗口区分额度耗尽 / 瞬时限流 / 余额不足；401 停用账号。
- **Codex 官方模型**：官方 token 且模型非池内别名时转发 `chatgpt.com/backend-api/codex`，不进池调度；池内请求剥离 Codex 私有字段。
- **Claude Code / Claude Desktop 的 Tierbend 模式**：内置官方模型保持可见并直达 Anthropic（`/v1/messages` 命中官方模型名且非池内路由/非聚合 id 时临时只读 `~/.claude/.credentials.json` 的 accessToken 转发 `{TIERBEND_CLAUDE_OFFICIAL_BASE:-https://api.anthropic.com}/v1/messages`，补 `anthropic-beta: oauth-2025-04-20` 与 `anthropic-version`，仅本机回环监听允许，缺凭据 401 绝不回落池子）；聚合池模型用独立命名追加（Claude Code `tb-claude-<slug>[1m]` 进 `modelPicker` 且 `replaceBuiltInOptions=false`，Desktop `claude-fable-tb-<6位数字>` 进 `inferenceModels`，官方条目在前）；Claude Code 子 Agent 默认 `CLAUDE_CODE_SUBAGENT_MODEL` + `CLAUDE_CODE_SUBAGENT_MODEL_FORCE=1` 指向池默认模型，Desktop 子 Agent 跟随主模型；官方日志 `provider="claude-official"`。
- **Claude Code v0.3.44 别名注入**：`ANTHROPIC_DEFAULT_HAIKU_MODEL`、`ANTHROPIC_DEFAULT_SONNET_MODEL`、`ANTHROPIC_DEFAULT_OPUS_MODEL`、`ANTHROPIC_DEFAULT_FABLE_MODEL` 及 `ANTHROPIC_SMALL_FAST_MODEL` 统一指向池内子模型 ID；不设置 `ANTHROPIC_MODEL`，主 Agent 明确选官方模型。升级后重新应用接入并在新会话核对实际路由。
- **Agent 接入**：先预览 diff，确认才写；启用前快照，停用按快照恢复；检测到用户修改默认拒绝，需 `force: true`。
- **界面语言**：`server.language` = `auto` / `zh` / `en`；英文词典在 `web/i18n_en.json`，前端 DOM 翻译，后端 `i18n::fmt` 同步输出。
- **配置热更新**：管理 API 保存后校验并原子替换 `AppState`；`host/port` 变更返回 `restart_required`。

## 5. 运行入口与配置

- 桌面：`tierbend` 或 `tierbend desktop [-c config]` → `launch_desktop` / `resolve_desktop_config`。
- 无头：`tierbend serve -c config.yaml` → `run_headless`；校验：`check`；路由：`routes`。
- 配置查找：显式 `-c` > 当前目录/程序目录及祖先 `config.yaml` > `%APPDATA%\Tierbend\config.yaml`（默认配置模板 `assets/config/default.yaml`）。
- 运行时文件：`config.yaml`、`config.yaml.bak`、`tierbend.db`（WAL/SHM）、`.tierbend/secrets.json`、`.tierbend/agents.json`、`.tierbend/tierbend.lock`。
- 端口：仓库默认配置 `15723`（Windows）；Docker 显式 `17523`。
- 路由：`/` 控制台、`/v1/*` API、`/agg/{agg}/v1/*` 聚合入口、`/api/*` 管理 API（panel token + Host/Origin 校验）、`/healthz`。
- 环境变量：`TIERBEND_HOME`、`TIERBEND_AGENTS_DIR`、`TIERBEND_LOCALAPPDATA`、`TIERBEND_APPDATA`、`TIERBEND_CODEX_OFFICIAL_BASE`、`TIERBEND_CLAUDE_OFFICIAL_BASE`、`TIERBEND_CLAUDE_USAGE_URL`、`TIERBEND_CODEX_USAGE_URL`、`TIERBEND_CODEX_RESET_CREDITS_URL`。

## 6. 验证方式

- 定向优先：
  - 协议/上游：`cargo test --no-default-features --test protocol_flow`
  - 调度/额度：`cargo test --no-default-features --test scheduling_pool`
  - Agent：`cargo test --no-default-features --test agents_flow`
  - 网关/API：`cargo test --no-default-features --test gateway_api`
  - 单模块：`cargo test --no-default-features --lib foundation::network`（模块名按需替换）
  - 结构/文档守卫：`cargo test --no-default-features --test structure`
- 全量（跨模块、公共行为或发版前）：`cargo test --no-default-features`；Windows 内存紧张时加 `CARGO_BUILD_JOBS=1`。
- 构建：`cargo build --release`；桌面安装包 `.\scripts\build-desktop.ps1`；Docker `.\scripts\build-docker.ps1` 或 `docker compose up -d --build`。
- 最近实际基线（2026-12-25，v0.3.44）：`cargo test --no-default-features --locked` 通过（71 单元 + 75 业务集成 + 7 结构守卫，共 153 项，0 失败）。
- 只做文档/地图维护不跑全量测试；引用基线时注明日期，不把旧记录伪装成本次运行。

## 7. 禁区与注意事项

- 不提交或泄露：`keys.env`、`.env`、`config.yaml`、`*.db*`、`.tierbend/`、`*.bak*`、`dist/`（均在 `.gitignore`）。
- 不修改真实用户客户端配置；Agent 注入/恢复必须走 `AgentRuntime` 与快照机制，测试用临时 `TIERBEND_HOME` 等变量。
- 管理 API 必须保留 panel token、Host/Origin/Sec-Fetch-Site 校验。
- 公开接口（`/v1`、`/agg`、`/api`）保持兼容，字段只增不删；改动同步测试与 README。
- `web/app.js`、`web/index.html` 统一 LF；`assets/brand/Tierbend.png` 是品牌源图，不要删除或随手格式化。
- 资源嵌入使用相对路径 `include_str!/include_bytes!`；移动资源必须同步 `src/gateway/server.rs`、`src/foundation/config.rs`、`src/foundation/i18n.rs`、`src/main.rs`、`tauri.conf.json`、`Dockerfile`、`README*.md`。
- 新增源码放在对应域目录并登记到该域 `mod.rs`；新增 Agent 只改 `assets/agents/*.yaml` 并登记 `gateway/agents.rs` 的 `BUILTIN_AGENTS`；新增 Logo 同步 `web/logos/` 与 `server.rs` 路由表。

## 8. 当前状态与下一步

- 当前版本：v0.3.44（2026-12-25）。
- 本次变更：Claude Code 接入将 haiku、sonnet、opus、fable 及 small-fast 模型别名统一映射至选定的聚合池子模型；保留官方模型直通能力，Claude Desktop 子 Agent 仍跟随主模型。中英文 README 已同步别名配置与实际路由验证说明。
- 基线：v0.3.44 全量测试 153 项通过（71 单元 + 75 业务集成 + 7 结构守卫）；其中 `agents_flow` 12/12、`gateway_api` 25/25。实际 Claude Code 客户端的主子模型路由仍需升级后在真实会话核对。
- 待办/搁置：资源池精准额度适配、更多官方额度适配器、Gemini CLI 原生入站等 README 中列出的后续事项。

## 9. 跨会话协作约定

- 继续任务前先读本文件；历史细节以 git 提交记录为准。
- 搜索从本文件和目标域 `mod.rs` 开始，不先扫描 `target/`、`dist/` 或忽略目录。
- 本文件与代码冲突时以代码为准，并在本次交付中修正本文件与相关文档。
