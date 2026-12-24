<p align="center">
  <img src="assets/brand/Tierbend.png" alt="Tierbend" width="112">
</p>

<h1 align="center">Tierbend</h1>

<h2 align="center">前沿智能，开源成本。</h2>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="#how-to-use">快速开始</a> ·
  <a href="#easyharness-tierbend">协作模式</a> ·
  <a href="LICENSE">MIT License</a>
</p>

---

## 万物皆有价。只有便宜的 Token，才是有价值的 Token。

**Tierbend — 打破成本藩篱，让前沿智能从特权走向日常。**

Tierbend 是一个模型API聚合网关。将前沿模型与高性价比模型接入同一套 Agent 工作流，让最强的智能负责决策，让充裕的套餐额度承担执行。

## 实战：1 : 10+

**官方模型 Token : 套餐池 Token**

在实际开发中，GPT-6.3 担任主 Agent，DeepSeek V4.1 Flash（OpenCode Go 套餐）承担子 Agent 工作。套餐池 Token 用量超过官方模型的十倍。

<p align="center">
  <img src="assets/tierbend-usage.png" alt="Tierbend 实战用量：聚合套餐池占比 91%" width="100%">
</p>

<p align="center"><sub>Tierbend 实际用量截图 · Codex 筛选口径下，聚合套餐池占比 91%。此为 Token 用量比例，非实际费用降幅。</sub></p>

| 角色 | 模型 | 职责 |
| :--- | :--- | :--- |
| 主 Agent | GPT-6.3 | 规划、决策、裁决 |
| 执行 Agent | DeepSeek V4.1 Flash | 实施、自检、修复 |
| 验收 Agent | DeepSeek V4.1 Flash | 独立验收、复验 |

以上是推荐组合，不是绑定关系。模型与套餐均可按任务和预算自由配置。

## Tierbend 如何工作

```mermaid
flowchart TD
    U[开发者] --> A[主 Agent · 前沿模型]
    A --> T[Tierbend · 本地网关]
    T -->|官方渠道| O[官方模型后端]
    A -->|任务委派| S[子 Agent · 执行 / 验收]
    S --> T
    T -->|套餐池渠道| P[额度感知调度]
    P --> G1[开源模型套餐 A]
    P --> G2[开源模型套餐 B]
    P --> G3[其他套餐 / API]
    S -->|成果与证据| A
```

主 Agent 决定谁来做，Tierbend 决定池内请求走哪个账号。支持官方直通的接入模式保留官方模型渠道，不参与套餐池调度。

- **统一入口**：兼容 OpenAI Responses、Chat Completions、Anthropic Messages，聚合多个供应商、多种模型和多个账号。
- **套餐调度**：综合周期额度、用量进度、并发与可用性调度请求，支持限流、冷却和故障转移，让已购额度得到充分利用。
- **Agent 接入**：内置 18 份接入清单，覆盖 Codex、Claude Code、OpenCode、ZCode 等。接入前预览配置变更，按需备份和恢复；Claude Desktop、Antigravity 为实验性接入。
- **Claude Code / Claude Desktop 的 Tierbend 模式（v0.3.43）**：内置官方 Claude 模型保持可见，经本机回环网关透明直通 Anthropic；聚合池模型用独立命名追加（Claude Code 为 `tb-claude-<别名>[1m]`，Claude Desktop 为 `claude-fable-tb-<6位数字>`，显示为 `供应商 / 模型`），走池子调度。Claude Code 的子 Agent 默认使用池内模型（`CLAUDE_CODE_SUBAGENT_MODEL` + `CLAUDE_CODE_SUBAGENT_MODEL_FORCE`）；Claude Desktop 的子 Agent 跟随主模型，不支持单独绑定。Tierbend 不保存、不刷新、不管理 Anthropic 凭据：官方请求仅临时只读本机 `~/.claude/.credentials.json` 的 accessToken 用于该次转发（不落盘、不进日志）；缺凭据直接返回 401，绝不回落池子。官方直通仅在本机回环监听（`127.0.0.1` / `localhost` / `::1`）下允许，否则 403。Claude Desktop 修改后需完全重启才生效。
- **用量可见**：查看实际模型、渠道、Token、套餐进度、重试链路与成本估算。

## How to use

### 01 / 启动 Tierbend

**Windows 桌面版**

需要 Rust、Windows 构建环境和 WebView2（Windows 11 通常已内置）。

```powershell
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
cargo build --release
.\target\release\tierbend.exe
```

如需生成安装包或便携版，执行 `.\scripts\build-desktop.ps1`（需要 Tauri 构建工具链）。预编译包发布后也可通过 [Releases](https://github.com/FrontierTools/Tierbend/releases) 安装。

**Docker 部署**

```sh
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
docker compose up -d --build
```

浏览器访问 `http://localhost:17523/`。

启动前可设置 `TIERBEND_CLIENT_KEY` 和 `TIERBEND_DASHBOARD_TOKEN`；未设置时，启动后可在本机获取自动生成的凭据：

```sh
docker exec tierbend cat /data/.tierbend/secrets.json
```

Dashboard Token 用于管理面板登录，Client Key 用于模型请求认证。请勿公开凭据，并限制服务的网络访问范围。

### 02 / 添加供应商

在「供应商」页面选择预设，填写 API Key，启用所需模型。根据已购套餐添加账号并设置适当的并发数。

支持实时额度查询的渠道会自动获取额度；其他渠道可按需要配置周期预算。可通过「聚合」页面创建独立模型池。

### 03 / 接入 Agent

以 Codex 的主官方、子聚合模式为例：

1. 添加 OpenCode Go，启用 DeepSeek V4.1 Flash。
2. 打开「Agent → Codex」，选择聚合与默认子模型，预览并启用接入。
3. 重启 Codex，主模型选择 GPT-6.3，保留 ChatGPT 官方登录。
4. 新建会话，配置下方的 Easyharness-Tierbend 项目提示词。
5. 下发一个子 Agent 任务，在「用量」中验证主请求走官方渠道、子请求走套餐池。

其他已支持的 Agent 可在接入面板中直接配置，无需手工修改其配置文件。

<details>
<summary><strong>手动接入兼容客户端</strong></summary>

| 部署方式 | Base URL |
| :--- | :--- |
| Windows | `http://127.0.0.1:15723/v1` |
| Docker | `http://127.0.0.1:17523/v1` |

普通 API 客户端身份验证使用 Tierbend 的 Client Key，而非上游 API Key。自定义聚合入口为 `/agg/{id}/v1`。

通过对应端口的 `/healthz` 检查服务状态。

</details>

## Easyharness-Tierbend

**Tierbend 管模型，Easyharness-Tierbend 管分工。**

接入多个模型并不代表它们会自动协作。主 Agent 如果仍然包揽全部工作，套餐模型就无法承担实际负载。

将以下提示词追加到项目根目录的 `AGENTS.md`，或作为 Codex 用户级规则放入 `~/.codex/AGENTS.md`。保留项目原有约束；多种 Agent 共用同一项目时，将各自的协作规则与共用项目事实分开。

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

主 Agent 定义问题，执行 Agent 交付成果，验收 Agent 检验证据。Tierbend 负责模型请求调度，不替 Agent 做任务决策，也不擅自降级主模型。

## Notes

- Tierbend 不提供模型额度。请使用已获授权的供应商账号及套餐。
- Claude Code / Claude Desktop 的官方直通按次只读本机 Claude 登录凭据，Tierbend 不保存、不刷新、不管理该凭据；Claude Desktop 子 Agent 跟随主模型，启用 Tierbend 模式后需完全重启 Desktop 生效。
- 数据目录：Windows 为 `%APPDATA%\Tierbend\`，Docker 为 `/data`。请勿公开密钥、配置备份与请求数据库。
- [供应商预设](assets/config/presets.yaml) · [Agent 接入清单](assets/agents/) · [Issues](https://github.com/FrontierTools/Tierbend/issues)
- 协作提示词文件：[`prompts/easyharness-tierbend.zh-CN.md`](prompts/easyharness-tierbend.zh-CN.md) · [`prompts/easyharness-tierbend.md`](prompts/easyharness-tierbend.md)
- 欢迎贡献代码。测试命令：`cargo test --no-default-features`；提交诊断信息前请脱敏。

MIT · [FrontierTools](https://github.com/FrontierTools)

**Bend the tier.**
