<p align="center">
  <img src="assets/brand/Tierbend.png" alt="Tierbend" width="112">
</p>

<h1 align="center">Tierbend</h1>
<h2 align="center">前沿智能，开源成本。</h2>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="#核心特色">核心特色</a> ·
  <a href="#tierbend-模式">Tierbend 模式</a> ·
  <a href="#how-to-use">快速开始</a> ·
  <a href="LICENSE">MIT License</a>
</p>

---

## 万物皆有价。只有便宜的 Token，才是有价值的 Token。

**Tierbend — 打破成本藩篱，让前沿智能从特权走向日常。**

Tierbend 是一个本地 API 聚合网关。把分散在不同供应商、不同账号的模型套餐汇聚成一个 API，通过额度感知调度和原生 Agent 接入，让前沿模型与高性价比套餐协同工作。

## 核心特色

### 01 / 套餐聚合：多份套餐，一个 API

将多个供应商、多个账号的 API 套餐纳入供应商池，统一封装为一个 API 入口。既可使用全部供应商，也可按需建立独立的聚合池，为不同项目或 Agent 分配不同的模型资源。

一个入口兼容 OpenAI Responses、Chat Completions 和 Anthropic Messages，客户端无需逐个管理上游账号。

### 02 / 自动调度：让每一份套餐额度物尽其用

根据套餐余量、额度周期的时间进度、并发负载和渠道状态，在可提供所请求模型的账号之间智能调度。

支持 5 小时、周、月等额度周期（取决于供应商），以及多种调度策略、限流、冷却和故障转移。避免一个账号提前耗尽而其他账号的额度闲置。实际请求渠道、额度、Token 用量与成本估算均可查看。

### 03 / 一键接入：让 Agent 立即具备聚合能力

在 Agent 面板选择聚合池和模型，预览后启用，Tierbend 自动写入对应客户端配置，无需手工拼接 API 地址与模型目录。

内置 18 份接入清单，覆盖 Codex、Claude Code、OpenCode、ZCode 等。支持配置备份与恢复。对于支持原生主子模型分离的客户端，可直接开启 Tierbend 模式；按需重启客户端即可生效。

## Tierbend 模式

**前沿模型掌舵，套餐模型干活。**

最昂贵的智能应该用在最有价值的地方。保留官方模型作为主 Agent，负责理解意图、规划、决策与最终裁决；将实施和独立验收交给高性价比套餐模型。

主 Agent 与子 Agent 在同一套原生 Agent 工作流内协作，无需另起一套独立的 Coding Agent。

```mermaid
flowchart TD
    U[开发者] --> A[主 Agent · 前沿模型]
    A -->|官方模型请求| T[Tierbend · 本地网关]
    A -->|任务委派| S[子 Agent · 执行 / 验收]
    S -->|套餐模型请求| T
    T -->|官方直通| O[官方模型后端]
    T -->|套餐池路由| P[额度感知调度]
    P --> G1[开源模型套餐 A]
    P --> G2[开源模型套餐 B]
    P --> G3[其他套餐 / API]
    S -->|成果与证据| A
```

主 Agent 决定任务交给谁；Tierbend 决定请求由哪个合适的账号处理。官方模型请求走官方渠道，套餐池请求走额度感知调度，两者职责独立，不会擅自将主模型降级。

### 提示词配置

**Tierbend 管模型，Easyharness-Tierbend 管分工。**

模型接入解决的是「能调用」，协作提示词解决的是「谁干活」。如果没有主动委派，再多套餐额度也无法替主 Agent 承担工作。

将 [Easyharness-Tierbend 中文提示词](prompts/easyharness-tierbend.zh-CN.md) 加入项目指令文件：

- **Codex**：项目根目录的 `AGENTS.md`，或用户级 `~/.codex/AGENTS.md`。
- **Claude Code**：项目的 `CLAUDE.md`。

保留已有项目约束，新增会话加载规则。不要覆盖其他客户端的专用协作规则。提示词遵循以下分工原则：

<details>
<summary><strong>复制项目提示词</strong></summary>

```markdown
# Easyharness-Tierbend

- 主 Agent 负责意图理解、规划、任务分派与最终裁决；实施工作交给使用已配置套餐模型的原生子 Agent。
- 任务明确目标、边界、交付物与可验证的验收条件，不限定实现思路。重大设计决策、阻塞和验收争议由主 Agent 处理。
- 执行 Agent 自主实施、自检和修复。需要独立验收的改动由另一子 Agent 按原始验收条件检查；执行 Agent 修复后复验，主 Agent 不重复劳动。
- 思考深度、上下文范围与验证范围由任务决定，而非项目规模。简单可逆任务直接局部实施并验证。
- 实质变化与关键决策写回现有项目记忆，不重复建档、不反复汇报。满足验收条件即交付。
```

</details>

完整版提示词：[`prompts/easyharness-tierbend.zh-CN.md`](prompts/easyharness-tierbend.zh-CN.md) · [`prompts/easyharness-tierbend.md`](prompts/easyharness-tierbend.md)。

### 实战：1 : 10+

**官方模型 Token : 套餐池 Token**

在实际开发中，GPT-6.3 担任主 Agent，DeepSeek V4.1 Flash（OpenCode Go 套餐）承担子 Agent 工作，套餐池 Token 用量超过官方模型的十倍。

<p align="center">
  <img src="assets/tierbend-usage.png" alt="Tierbend 实战用量：聚合套餐池占比 91%" width="100%">
</p>

<p align="center"><sub>实际开发用量 · Codex 筛选口径下，聚合套餐池占比 91%。此为 Token 用量比例，非实际费用降幅。</sub></p>

| 角色 | 模型 | 职责 |
| :--- | :--- | :--- |
| 主 Agent | GPT-6.3 | 规划、决策、裁决 |
| 执行 Agent | DeepSeek V4.1 Flash | 实施、自检、修复 |
| 验收 Agent | DeepSeek V4.1 Flash | 独立验收、复验 |

这是实战推荐组合，并非品牌绑定。模型与套餐可以根据能力、预算及客户端支持情况更换。

<details>
<summary><strong>客户端兼容性与官方直通说明</strong></summary>

| 客户端 | Tierbend 接入能力 |
| :--- | :--- |
| Codex | 官方主模型直通，聚合池模型可设为默认原生子 Agent |
| Claude Code | v0.3.43 起支持官方模型直通与聚合模型并存，默认子 Agent 可指向套餐池 |
| Claude Desktop | v0.3.43 起官方模型与聚合模型并存；子 Agent 跟随主模型，尚不能独立绑定 |
| OpenCode、ZCode 等其他客户端 | 按接入清单提供聚合 API；主子模型分离取决于客户端能力 |

Claude Code 的池内模型别名为 `tb-claude-<别名>[1m]`，默认子模型通过 `CLAUDE_CODE_SUBAGENT_MODEL` 与 `CLAUDE_CODE_SUBAGENT_MODEL_FORCE` 配置。自 v0.3.44 起，接入时还会将 `ANTHROPIC_DEFAULT_HAIKU_MODEL`、`ANTHROPIC_DEFAULT_SONNET_MODEL`、`ANTHROPIC_DEFAULT_OPUS_MODEL`、`ANTHROPIC_DEFAULT_FABLE_MODEL` 和 `ANTHROPIC_SMALL_FAST_MODEL` 统一指向选定的池内模型 ID。不强制设置 `ANTHROPIC_MODEL`；主 Agent 应明确选择官方模型，而非已重映射的简写别名。升级后重新应用 Claude Code 接入配置，并在新会话中验证主、子 Agent 的实际路由。

Claude Desktop 池内模型别名为 `claude-fable-tb-<6位数字>`，显示为供应商 / 模型，变更后须完全重启。

Claude 官方直通仅允许本机回环监听。Tierbend 按次只读本机 `~/.claude/.credentials.json` 的 accessToken 用于官方转发，不保存、不刷新、不记录该凭据；无凭据时返回 401，非回环监听返回 403，不回退到套餐池。Claude Desktop、Antigravity 接入属于实验性功能。

</details>

## How to use

### 01 / 下载或部署

可从 [Releases](https://github.com/FrontierTools/Tierbend/releases) 获取已发布版本，也可直接从源码构建。

**Windows 桌面版**（需要 Rust、Windows 构建环境与 WebView2）

```powershell
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
cargo build --release
.\target\release\tierbend.exe
```

需要安装包或便携版，可执行 `.\scripts\build-desktop.ps1`（需要 Tauri 构建工具链）。

**Docker 部署**

```sh
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
docker compose up -d --build
```

打开 `http://localhost:17523/`。启动前可设置 `TIERBEND_CLIENT_KEY` 和 `TIERBEND_DASHBOARD_TOKEN`，未设置时可在本机读取自动生成的凭据：

```sh
docker exec tierbend cat /data/.tierbend/secrets.json
```

Dashboard Token 用于管理面板，Client Key 用于 API 请求认证。请妥善保管凭据，限制服务的网络访问范围。

### 02 / 聚合套餐

在「供应商」添加账号、API Key 与模型，设置并发及额度周期，支持的渠道可自动查询实时额度。在「聚合」选择所需供应商与账号，组成模型池。

### 03 / 一键接入 Agent

以 Codex 的 Tierbend 模式为例：

1. 添加 OpenCode Go，启用 DeepSeek V4.1 Flash。
2. 在「Agent → Codex」选择聚合与默认子模型，预览并启用。
3. 重启 Codex，主模型选择 GPT-6.3，保留官方 ChatGPT 登录。
4. 新建会话并加载 Easyharness-Tierbend 提示词。
5. 委派一个子 Agent 任务，通过「用量」确认主请求走官方、子请求走套餐池。

<details>
<summary><strong>手动接入兼容客户端</strong></summary>

| 部署 | Base URL |
| :--- | :--- |
| Windows | `http://127.0.0.1:15723/v1` |
| Docker | `http://127.0.0.1:17523/v1` |

普通 API 请求使用 Tierbend 的 Client Key。自定义聚合入口为 `/agg/{id}/v1`；服务健康检查为对应端口的 `/healthz`。

</details>

## Notes

- Tierbend 不提供模型额度，请使用获授权的供应商账号与套餐，并遵守各服务条款。
- 本地数据目录：Windows `%APPDATA%\Tierbend\`，Docker `/data`。勿公开密钥、配置备份及请求数据库。
- [供应商预设](assets/config/presets.yaml) · [Agent 接入清单](assets/agents/) · [Issues](https://github.com/FrontierTools/Tierbend/issues)
- 欢迎贡献代码；测试命令 `cargo test --no-default-features`，提交诊断信息前请脱敏。

MIT · [FrontierTools](https://github.com/FrontierTools)

**Bend the tier.**
