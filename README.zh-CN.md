<p align="center">
  <img src="assets/brand/Tierbend.png" alt="Tierbend" width="112">
</p>

<h1 align="center">Tierbend</h1>

<h2 align="center">前沿智能，开源成本。</h2>

<p align="center">
  <strong>上位模型掌舵，高性价比模型干活。</strong>
</p>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="#how-to-use">快速开始</a> ·
  <a href="#easyharness-tierbend">协作模式</a> ·
  <a href="LICENSE">MIT License</a>
</p>

---

## 一个旗舰模型，一整支开发团队

前沿模型擅长理解意图、制定方案、驾驭复杂项目。没必要让它把宝贵的额度耗在每一行代码、每一次测试和每一个小修复上。

Tierbend 是为这种分工设计的自托管模型网关。保留官方模型作为主智能体，将高性价比套餐模型接入原生子智能体，由 Tierbend 在多个账号之间调度请求。

### 1 : 10+

**官方模型 Token : 套餐池 Token**

<table>
<tr><td>GPT-6.3 · ChatGPT 官方</td><td>█</td></tr>
<tr><td>DeepSeek V4.1 Flash · OpenCode Go</td><td>██████████+</td></tr>
</table>

在作者的日常开发实践中，套餐池 Token 用量超过官方模型的十倍，占两类 Token 总量的 **90% 以上**。

GPT-6.3 担任原生 Codex 主智能体，DeepSeek V4.1 Flash 担任原生子智能体。不需要额外打开另一套 coding agent 手工派活。

以上是作者报告的实战 Token 使用比例，不是标准化跑分，也不等于节省 90% 的实际费用。结果取决于任务结构、模型价格、套餐额度与智能体行为。

## Tierbend 如何工作

```mermaid
flowchart TD
    U[开发者] --> A[Codex · 主智能体]
    A --> T[Tierbend · 本地网关]
    T -->|官方模型| O[ChatGPT 官方后端]
    A -->|原生子智能体| S[执行 / 验收]
    S --> T
    T -->|池内模型| P[额度感知调度]
    P --> G1[OpenCode Go · 账号 1]
    P --> G2[OpenCode Go · 账号 2]
    P --> G3[其他已配置账号]
    S -->|成果与证据| A
```

网关负责请求路由，主智能体决定如何分工。池内请求依据账号额度、并发和可用状态进行调度，官方模型请求保持走官方后端。

### 核心能力

- **统一入口**：同时支持 OpenAI Responses、Chat Completions 与 Anthropic Messages。
- **套餐额度调度**：多账号池，支持 5 小时、周、月等额度周期（视供应商而定），并发控制、冷却与故障转移。
- **原生 Agent 接入**：覆盖 Codex、Claude Code、OpenCode、ZCode 等，内置 18 份接入清单；Claude Desktop、Antigravity 为实验性接入。
- **用量透明**：查看实际模型、账号、Token、重试链路、延迟、额度与成本估算。
- **本地优先**：Windows 桌面托盘与控制台，或 Docker 无头部署；接入前可预览和备份客户端配置。

## How to use

### 1. 启动 Tierbend

可直接从 [Releases](https://github.com/FrontierTools/Tierbend/releases) 下载 Windows 安装包或便携版，也可以从源码构建。

**Windows**

需要 Rust、Windows 构建环境和 WebView2（Windows 11 通常已内置）。

```powershell
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
cargo build --release
.\target\release\tierbend.exe
```

Releases 中提供 Windows 安装包 `Tierbend_<版本>_x64-setup.exe` 与便携版 `Tierbend-<版本>-portable-win64.zip`（解压后保持 `Tierbend.exe` 与 `WebView2Loader.dll` 同目录）。如需本地重新打包，可运行 `.\scripts\build-desktop.ps1`（需要 Tauri 构建工具链）。

**Docker**

```sh
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
docker compose up -d --build
```

浏览器访问 `http://localhost:17523/`。启动前可自设环境变量 `TIERBEND_CLIENT_KEY` 与 `TIERBEND_DASHBOARD_TOKEN`，也可在本机查看启动时自动生成的凭据：

```sh
docker exec tierbend cat /data/.tierbend/secrets.json
```

dashboard token 用于管理面板登录，client key 用于模型请求认证。妥善保管两者，并限制服务的网络访问范围。

### 2. 建立套餐模型池

在「供应商」中添加 OpenCode Go，填写账号 API Key，选择 DeepSeek V4.1 Flash。按需要添加其他已获授权的账号。

设置各账号适当的并发数。Tierbend 对支持的供应商查询实时额度，依据配置的额度周期与账号状态调度请求。

### 3. 接入 Codex，保留官方主模型

推荐配置：

| 职责 | 模型 | 渠道 |
| :--- | :--- | :--- |
| 主智能体 / 规划 / 裁决 | GPT-6.3 | ChatGPT 官方登录 |
| 执行智能体 | DeepSeek V4.1 Flash | OpenCode Go 套餐 |
| 独立验收智能体 | DeepSeek V4.1 Flash | OpenCode Go 套餐 |

1. 打开「Agent → Codex」，选择聚合与作为默认子模型的池内模型。
2. 预览配置变更，启用接入。
3. 重启 Codex，主模型继续选择官方 ChatGPT 模型。
4. 新建会话，配置下方的项目提示词。
5. 下发一个小型原生子智能体任务，在 Tierbend「用量」中确认主请求走官方、子请求走套餐池。

Tierbend 配置 Codex 模型目录及默认子模型，无需将主模型替换为第三方别名，官方登录仍然保留。实际模型可用性取决于账号权限及客户端版本。

### 4. 接入其他客户端

| 部署方式 | Base URL |
| :--- | :--- |
| Windows | `http://127.0.0.1:15723/v1` |
| Docker | `http://127.0.0.1:17523/v1` |

客户端使用 Tierbend 的 client key，而非上游供应商的 API Key。

自定义聚合提供 `/agg/{id}/v1` 独立入口，可通过 Agent 面板选择聚合，也可手动配置兼容客户端。服务状态可通过对应监听端口的 `/healthz` 检查。

## Easyharness-Tierbend

**Tierbend 管模型，Easyharness-Tierbend 管分工。**

仅仅接入多个模型，并不会自动降低成本。如果主智能体包揽所有工作，再多的套餐额度也只能闲着。

**提示词是分流调度生效的前提。** Tierbend 只负责请求路由，不会擅自把主智能体请求降级到套餐池；如果主智能体包揽所有工作，套餐额度只会闲置。必须在提示词中明确要求主智能体与子智能体分工：主智能体负责规划、分派和裁决，实现工作交给使用已配置套餐模型的原生子智能体，才能让主请求走官方模型、子请求走套餐池，实现分流调度。

项目已内置提示词文件，可直接复制使用：

- 中文版：[`prompts/easyharness-tierbend.zh-CN.md`](prompts/easyharness-tierbend.zh-CN.md)
- English：[`prompts/easyharness-tierbend.md`](prompts/easyharness-tierbend.md)

将对应规则追加至 Codex 项目根目录的 `AGENTS.md`，或放入 `~/.codex/AGENTS.md` 作为用户级规则。保留现有项目约束。同一项目使用多个客户端时，建议各客户端保留自己的全局协作规则，项目文件仅记录共同事实。

<details>
<summary><strong>复制项目提示词（同 prompts/easyharness-tierbend.zh-CN.md）</strong></summary>

```markdown
# Easyharness-Tierbend

- 主智能体负责意图理解、规划、任务分派与最终裁决。实施工作
  交给使用已配置套餐模型的原生子智能体。
- 先读项目地图（`AGENTS.md` 或模块入口），按地图定位最小文件集
  合再读代码；不要一上来就全仓扫描或做无关的全局审查。
- 任务明确目标、边界、交付物与可验证的验收条件，不限定实现
  思路。重大设计决策、阻塞和验收争议由主智能体处理。
- 执行智能体自主实施、自检与修复。需独立验收的改动由另一
  子智能体按原始任务要求检验证据；主智能体不重复劳动。
- 思考深度、上下文范围与验证范围取决于任务而非项目规模。
  简单可逆任务只做局部实施和针对性验证。
- 实质变化与关键决策写回已有项目记忆，不重复建档、不反复
  汇报。满足验收条件即交付。
```

</details>

主智能体定义问题，执行智能体交付成果，验收智能体审查需要独立验收的改动。发现问题则交回执行智能体修复并复验。Tierbend 负责请求调度，不会擅自把主模型请求降级为廉价模型。

## 用量是过程，交付才是结果

「用量」展示每次请求的实际模型、账号、套餐进度与成本估算。结合任务验收结果，可以比较 Token 分布、重试、套餐消耗和实际开销。

1:10+ 是一次实战观察。真正值得优化的是每项合格交付的成本。

## 其他说明

- Tierbend 不提供付费模型额度。供应商账号、凭据、套餐资格由使用者自行准备。
- Windows 默认数据目录为 `%APPDATA%\Tierbend\`，Docker 为 `/data`。不要公开密钥、配置备份和请求数据库。
- 不同供应商和客户端的接入验证程度有所差异，请参阅[供应商预设](assets/config/presets.yaml)及 [Agent 接入清单](assets/agents/)。
- 协作提示词文件位于 [`prompts/`](prompts/)（Easyharness-Tierbend，中英文两份）。
- 欢迎提交 Issue 与 PR。贡献代码前请运行 `cargo test --no-default-features`，提交诊断信息时注意脱敏。

MIT · [FrontierTools](https://github.com/FrontierTools)

**Bend the tier.**
