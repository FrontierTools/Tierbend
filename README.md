# Tierbend

**A local multi-provider, multi-account API aggregation pool — one `/v1` endpoint, quota-aware scheduling.**
**本地多厂商、多账号 API 聚合池 —— 一个本地 `/v1` 入口，按并发、限速、亲和、压缩与套餐额度自动调度。**

- Desktop runtime (Windows, Tauri / WebView2, tray) and headless Docker deployment (`serve`). / 提供 Windows 桌面版与 Docker 无头部署版。
- Does not depend on CC Switch, and does not read CC Switch's database or quotas. / 不依赖 CC Switch，不读取 CC Switch 的数据库或额度。
- Does not modify Codex/Claude configs unless you enable an Agent integration in the panel. / 不修改 Codex/Claude 配置，除非在「Agent」页面主动启用接入。

## Download & Installation / 下载与安装

### System Requirements / 系统要求

- **Windows**: Windows with Microsoft Edge WebView2 Runtime (included in Windows 11 by default). / Windows，需有 Microsoft Edge WebView2 Runtime（Windows 11 默认自带）。
- **Docker**: Docker Engine / Docker Compose, Linux container (image built on `debian:bookworm-slim`, `linux/amd64`). / Docker Engine / Docker Compose，Linux 容器（基于 `debian:bookworm-slim`，`linux/amd64`）。
- **Build from source / 源码构建**: Rust stable (`cargo 1.100.1` is the currently verified toolchain). / Rust 稳定版（当前验证工具链为 `cargo 1.100.1`）。

### Windows Package / Windows 安装包

Build from source on Windows (the desktop executable is a Rust + Tauri 2 GUI binary with embedded console assets):

```powershell
cargo build --release
.\scripts\build-desktop.ps1
```

- `cargo build --release` produces `target\release\tierbend.exe` (GUI subsystem).
- `.\scripts\build-desktop.ps1` builds the NSIS installer and copies the portable executable to `dist\`:
  - `dist\Tierbend_*_x64-setup.exe` (installer, requires `npx @tauri-apps/cli@^2`)
  - `dist\portable\Tierbend.exe` + `dist\portable\WebView2Loader.dll`
- `dist\` is a local build output directory and is not committed to the repository. / `dist\` 为本地构建产物目录，不提交到仓库。

Windows 默认数据目录为 `%APPDATA%\Tierbend\`（`config.yaml`、`tierbend.db`、`.tierbend\secrets.json`）。

### Docker Package / Docker 部署包

The repository includes a headless Docker deployment package (only `tierbend serve`, no Tauri window):

| File / 文件 | Purpose / 用途 |
|---|---|
| `Dockerfile` | Multi-stage build: `rust:1-bookworm` builder → `debian:bookworm-slim` runtime |
| `docker-compose.yml` | Compose service, named volume `tierbend-data`, port `17523` |
| `docker/config.yaml` | Default container config mounted at `/data/config.yaml` |
| `docker/entrypoint.sh` | Creates `/data/config.yaml` on first boot, drops privileges to `tierbend` (UID 10001), runs `tierbend serve` |
| `.dockerignore` | Keeps local databases, keys, `dist/`, `config.yaml`, `.tierbend/` and other local files out of the build context |

**Build the image / 构建镜像**

```powershell
docker build -t frontier-tools/tierbend:latest .
# or / 或
.\scripts\build-docker.ps1
```

**Run with `docker run` / 使用 docker run 运行**

```powershell
docker run -d --name tierbend --restart unless-stopped `
  -p 17523:17523 `
  -v tierbend-data:/data `
  -e TZ=Asia/Shanghai `
  -e TIERBEND_CLIENT_KEY=sk-your-client-key `
  -e TIERBEND_DASHBOARD_TOKEN=your-admin-token `
  frontier-tools/tierbend:latest
```

**Run with Docker Compose / 使用 Docker Compose 运行**

```powershell
$env:TIERBEND_CLIENT_KEY="sk-your-client-key"
$env:TIERBEND_DASHBOARD_TOKEN="your-admin-token"
docker compose up -d --build
```

or leave them unset and read the auto-generated values after startup:

```powershell
docker compose up -d --build
docker exec tierbend cat /data/.tierbend/secrets.json
```

**Container details / 容器说明**

- Container listens on `0.0.0.0:17523`; map it with `-p 17523:17523`. / 容器内监听 `0.0.0.0:17523`，通过 `-p 17523:17523` 映射。
- Persistent data lives in `/data` (`config.yaml`, `tierbend.db`, `.tierbend/secrets.json`, `.tierbend/agents.json`). Use a named volume or bind mount a writable host directory. / 持久化数据在 `/data`（`config.yaml`、`tierbend.db`、`.tierbend/secrets.json`、`.tierbend/agents.json`）；使用命名卷或挂载宿主可写目录。
- `TIERBEND_CLIENT_KEY` sets the `/v1` client API key; `TIERBEND_DASHBOARD_TOKEN` sets the panel/admin token. If blank or omitted, Tierbend generates random values and stores them in `/data/.tierbend/secrets.json`. / 留空或未设置时自动生成随机值并写入 `/data/.tierbend/secrets.json`。
- The default `docker/config.yaml` contains a placeholder provider (`example`, `example-model`); add your real providers via the panel or by editing `/data/config.yaml` (provider account keys can use `api_key_env` with container environment variables). / 默认配置只有占位供应商，请通过面板添加真实供应商，或在 `/data/config.yaml` 中配置并把账号的 `api_key_env` 指向容器环境变量。
- Health check / 健康检查:

```powershell
curl http://127.0.0.1:17523/healthz
docker ps --filter name=tierbend
```

- Logs / 查看日志:

```powershell
docker logs -f tierbend
```

- Update / 更新:

```powershell
docker compose build --pull
docker compose up -d
```

- Browser console / 浏览器控制台: open `http://127.0.0.1:17523/` (or your server IP). Unlike the desktop window, the browser does not receive the panel token automatically; enter the `dashboard_token` from `TIERBEND_DASHBOARD_TOKEN` or `/data/.tierbend/secrets.json` on the 401 login screen. / 浏览器登录需要在 401 页面输入 `dashboard_token`。
- API base URL / API 地址: `http://127.0.0.1:17523/v1` (Windows desktop default port is `15723`). / Docker 默认端口 `17523`，Windows 桌面默认端口 `15723`。

### Build from Source / 源码构建

```powershell
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
cargo build --release                       # Windows desktop executable (GUI subsystem)
cargo build --release --no-default-features # CLI/library build without Tauri (same mode as Docker)
.\target\debug\tierbend.exe serve           # headless service
.\target\debug\tierbend.exe check           # validate config and print summary
```

GitHub Actions CI runs `cargo test --no-default-features --locked` on `windows-latest`.

## Quick Start / 快速开始

1. **Start Tierbend / 启动** — on Windows run `dist\portable\Tierbend.exe` (or the installer); with Docker run the commands above. / Windows 运行 `Tierbend.exe`；Docker 使用上述命令。
2. **Open the console / 打开控制台** — desktop opens the built-in console automatically; Docker opens `http://<host>:17523/` in a browser and logs in with `dashboard_token`. / 桌面版自动登录控制台；Docker 浏览器访问并输入 `dashboard_token`。
3. **Add a provider / 添加供应商** — go to 「供应商 / Providers」→ add provider → search/select a preset → fill API Key and select models → save. Saving validates, backs up the config, writes atomically and hot-reloads. / 在「供应商」页选择预设、填写 API Key 和模型；保存前校验、备份并热重载。
4. **Point a client at Tierbend / 接入客户端** — API Base URL is `http://<host>:<port>/v1`, client key is `server.client_keys[0]` (or the value you set in `TIERBEND_CLIENT_KEY`). / API 地址为 `http://<host>:<port>/v1`，客户端密钥为 `server.client_keys[0]`（或 `TIERBEND_CLIENT_KEY`）。
5. **Optional: enable an Agent / 可选：接入 Agent** — use 「Agent」 page switches; each enable shows a preview diff first, snapshots the target file, and can restore it on disable. / 在「Agent」页打开开关，先预览 diff 再写入，停用按快照恢复。
6. **Check usage / 查看用量** — the 「用量 / Usage」 page shows token usage, estimated cost, request logs with attempt chains, and quota probes. / 「用量」页显示 Token、成本估算、请求日志（含尝试链）与额度探测。

Supported API endpoints / 支持的接口：

| Endpoint / 接口 | Description / 说明 |
|---|---|
| `/v1/models` | Model list (Anthropic shape is returned for Anthropic model discovery requests) |
| `/v1/responses` | OpenAI Responses (also accepts WebSocket upgrade), `/v1/responses/compact` |
| `/v1/chat/completions` | OpenAI Chat Completions (streaming supported) |
| `/v1/messages` | Anthropic Messages (streaming supported) |
| `/v1/messages/count_tokens` | Anthropic token counting estimate |
| `/agg/{agg}/v1/...` | Custom aggregation-scoped entry for the same endpoint set |
| `/healthz` | Health check (`status`, `db`, `version`, account summary) |

## Features / 功能

### Provider Management / 供应商管理

- **18 provider presets** in `presets.yaml`: DeepSeek, OpenCode, OpenAI, 智谱 BigModel, Kimi (Moonshot), MiniMax, SiliconFlow, OpenRouter, StepFun, Xiaomi MiMo, 火山方舟 (Volcengine), Ollama Cloud, PPIO, 千问 / 阿里云百炼, Novita AI, Anthropic Claude, Command Code, 88API. Presets contain endpoint URLs, auth method, protocol hints, quota/balance probe information and model suggestions; entries not verified are marked `verified: false` in the file. / `presets.yaml` 内置 18 家供应商预设，未实测项标记 `verified: false`。
- **Provider accounts**: multiple accounts per provider with concurrency slots (`max_concurrency` default 3, range 1–6, soft cap), RPM/TPM rate limits, per-account proxy policy, quota period/limit/model multipliers and reasoning-level declarations. / 每个供应商可配多账号，支持并发软上限、RPM/TPM、代理、额度/倍率与思考档位。
- **Hot reload & backup**: panel edits back up to `config.yaml.bak`, then atomically replace and reload the config. Changes to `server.host` / `server.port` return `restart_required` and need a restart; other settings apply immediately. / 面板保存前备份为 `.bak`，保存后热重载；仅监听地址/端口变更返回 `restart_required` 并需重启。
- **Config editing**: `config.yaml` supports `${VAR}` environment expansion and `.env` / `keys.env` loading next to the config file; account keys can use `api_key` or `api_key_env`. / 配置支持 `${VAR}` 环境变量展开与同目录 `.env`/`keys.env`。

### Aggregation / 聚合

- **Default aggregation** 「全部供应商」 automatically includes all configured providers, accounts and models.
- **Custom aggregations** select providers and optionally a subset of accounts per provider; they are exposed under `/agg/{id}/v1`. / 可新建自定义聚合，按供应商及账号子集创建独立入口 `/agg/{id}/v1`。
- **Default model name** can be renamed in place; the display name is used in Agent injection, `/v1/models` and the Codex model catalog, while requests resolve back to the real route alias. / 可改默认聚合模型展示名，请求时解析回真实路由别名。

### Quota-aware Scheduling / 额度调度

- **Routing strategies**: `tiered` (default), `progress`, `quota`, `least_busy`, `priority`, `round_robin`.
- **Three-layer percentage scheduling (`tiered`)**: all plan quotas are normalized to remaining percentage; each layer scores `1 + time_progress − used_ratio`; layer order monthly → weekly → 5-hour; a 6% sync pool rotates near-top accounts; account concurrency slots are a soft cap with overflow (`soft_cap=overflow`). / 三层百分比调度：月 → 周 → 5 小时，按相对时间进度的剩余裕量评分，6% 同步池，并发槽位为软上限。
- **Failover & cooldowns**: 429 / 5xx cooldown and failover; 401 disables an account and persists it in SQLite; changing a key can automatically re-enable accounts disabled by 401. / 429/5xx 冷却与故障转移，401 停用并持久化，换 Key 后可自动恢复。
- **Error classification**: 429 is classified using HTTP status, structured error codes/messages, `Retry-After` and live quota windows to distinguish quota exhaustion, transient rate limit and insufficient balance.
- **Live quota probes**: OpenCode Go `GET /zen/go/v1/usage`, DeepSeek `/user/balance`, or a provider `usage_url`; cached with TTL, urgent TTL, single-flight refresh, reset-time watcher and manual `GET /api/quota?refresh=1`. Other accounts fall back to configured `quota` cycle budgets. / 实时额度探测带缓存、节流与重置时间刷新。
- **Official subscription quotas**: `/api/official-quota` reads locally logged-in Codex / Claude Code credentials (read-only, never logged) and queries official usage endpoints for comparison cards. / 只读本机官方登录凭据查询官方额度，用于用量对比。

### Agent Integrations / Agent 接入

18 configuration manifests in `agents/*.yaml`; each integration previews changes and shows a redacted diff before writing, snapshots the original file to `.tierbend/agents.json`, and restores on disable. If the client file was modified afterwards, disable refuses to overwrite unless `force` is used. / 18 份 YAML 接入清单；启用前预览、写入前快照、停用恢复，检测到用户改动默认拒绝覆盖，可强制恢复。

| Agent | Protocol / 协议 | Target / 写入目标 |
|---|---|---|
| Claude Code | Anthropic Messages | `~/.claude/settings.json`, `~/.claude.json` |
| Claude Desktop (experimental) | Anthropic Messages | `{localappdata}/Claude-3p/configLibrary/...` (profile, meta, desktop config) |
| Codex | OpenAI Responses | `~/.codex/config.toml`, `~/.codex/tierbend-model-catalog.json` |
| Antigravity (experimental) | OpenAI-compatible | `~/.gemini/config/config.json` |
| Grok Build | Responses | `~/.grok/config.toml` |
| OpenCode | OpenAI-compatible | `~/.config/opencode/opencode.json` |
| OpenClaw | OpenAI-compatible | `~/.openclaw/openclaw.json` |
| Hermes | OpenAI-compatible | `~/.hermes/config.yaml` |
| Pi | OpenAI-compatible | `~/.pi/agent/models.json` |
| MiniMax Code | OpenAI-compatible | `~/.minimax/config.yaml` |
| Kimi Code | OpenAI-compatible | `~/.kimi-code/config.toml` |
| DeepSeek Harness | OpenAI-compatible | `~/.dsh/profiles/{web,desktop}/cordis.patch.yml` |
| Oh My Pi | OpenAI-compatible | `~/.omp/agent/models.yml` |
| GitHub Copilot CLI | OpenAI-compatible | `~/.copilot/providers.json` |
| WorkBuddy | OpenAI-compatible | `~/.workbuddy/models.json`, `~/.workbuddy-ai/models.json` |
| CodeBuddy CLI | OpenAI-compatible | `~/.codebuddy/models.json` |
| ZCode | OpenAI-compatible | `~/.zcode/v2/provider_config.json` |
| Qoder CLI | OpenAI-compatible | `~/.qoder/settings.json`, `~/.qoder-cn/settings.json` |

- Each Agent card allows selecting an aggregation, a pool model, and (where supported) a custom config file path. / 每张卡片可选择聚合、池内模型（部分支持自定义配置文件路径）。
- Claude Code / Claude Desktop support slot mappings for official model slots; Codex / Antigravity support configurable context windows. / Claude Code / Desktop 支持官方模型槽位映射；Codex / Antigravity 支持上下文上限配置。
- Codex special mode: the main model keeps the official ChatGPT login; official model requests are forwarded directly to ChatGPT backend without pool scheduling, while pool aliases are scheduled normally. / Codex 保留官方登录，官方请求直接转发、不进入池子调度，池内模型正常调度。
- Claude Desktop / Antigravity manifests are marked experimental in their manifests; verify in your environment. / Claude Desktop / Antigravity 清单标注为实验性。

### Usage & Cost / 用量与成本

- Local request logs persisted in SQLite (`tierbend.db`) with attempt chains, decision reasons (`x-tierbend-reason` response header), token usage, cache hit, speed/TTFT, and estimated cost from local `pricing`. / SQLite 记录请求日志、尝试链、决策原因与本地成本估算。
- Request body decoding supports `Content-Encoding: zstd / gzip / deflate / br`; inbound protocols (Responses / Anthropic Messages / Chat) are translated to the provider's configured `wire` (`responses` or `chat`). / 入站请求体支持 zstd/gzip/deflate/br，协议按供应商 `wire` 转换。
- Quota history & progress chart API: `/api/quota/history`; panel views show pool usage/progress, Tierbend-mode usage, per-account gauge cards and logs. / 提供额度历史与进度、逐账号额度卡片与日志。

### Interface & Language / 界面与语言

- Windows tray icon with pool remaining, 24h usage and per-account remaining.
- Web console is embedded in the binary (`include_str!`), no separate frontend server.
- Bilingual UI (`zh` / `en` / `auto`): `server.language` in config or 「配置 → 语言」 panel; `auto` follows the OS locale, non-Chinese falls back to English. / 中英双语界面，`server.language` 支持 `auto` / `zh` / `en`。

## FAQ / 常见问题

<details>
<summary><strong>Where are the data and secret files stored? / 数据和密钥保存在哪里？</strong></summary>

- **Windows**: by default `%APPDATA%\Tierbend\` contains `config.yaml`, `tierbend.db` (and `-shm`/`-wal`), `.tierbend\secrets.json` (auto-generated client key / dashboard token), `.tierbend\agents.json` (Agent file snapshots). A `config.yaml` next to the executable or current directory is used first. / 默认在 `%APPDATA%\Tierbend\`，exe 同目录或当前目录的 `config.yaml` 优先。
- **Docker**: `/data/` contains the same files (`config.yaml`, `tierbend.db`, `.tierbend/secrets.json`, `.tierbend/agents.json`). / Docker 中在 `/data/`。
- Save-time backups are written next to config as `config.yaml.bak`; do not commit `config.yaml`, `keys.env`, `.env`, `*.db*`, `.tierbend/` or `*.bak*` to Git. / `.bak`、密钥与数据库不要提交到 Git。

</details>

<details>
<summary><strong>How do I log in to the panel? / 如何登录面板？</strong></summary>

The desktop window injects the panel token automatically. When opening the console from a normal browser (including Docker), the 401 login screen asks for `dashboard_token`: use the `TIERBEND_DASHBOARD_TOKEN` value, or read it from `data/.tierbend/secrets.json` (`dashboard_token`). Management API requests also require same-origin/Host checks. / 桌面窗口自动注入口令；普通浏览器或 Docker 打开时，用配置的口令或 `.tierbend/secrets.json` 中的 `dashboard_token` 登录。管理 API 还校验 Host / 同源。

</details>

<details>
<summary><strong>What are the default ports? / 默认端口是多少？</strong></summary>

Windows default config listens on `127.0.0.1:15723`; the Docker default config listens on `0.0.0.0:17523` inside the container. Change `server.host` / `server.port` in `config.yaml`, then restart Tierbend. / Windows 默认 `15723`，Docker 默认 `17523`；修改 `server.host`/`server.port` 后需要重启。

</details>

<details>
<summary><strong>Why does the Docker container show an "example" provider and disabled account? / 为什么 Docker 默认显示 example 供应商和停用账号？</strong></summary>

The default container config is a placeholder with no API key (`api_key_env: EXAMPLE_API_KEY`); accounts without a resolved key stay disabled and are not scheduled. Add your own providers in 「供应商」 or edit `/data/config.yaml`; save the config and Tierbend reloads it. / 默认配置是占位示例，未配置 Key 的账号保持停用；请在面板添加真实供应商或编辑 `/data/config.yaml`。

</details>

<details>
<summary><strong>Which providers support live quota percentages? / 哪些供应商支持实时额度百分比？</strong></summary>

Live probes currently support OpenCode Go (`/zen/go/v1/usage`), DeepSeek balance (`/user/balance`), and any provider configured with `usage_url` (https or loopback http). Other providers need `quota` cycle settings (limit/period) for budget-based percentage; otherwise they are treated as free/unmetered channels or shown with balance only. / 实时探测支持 OpenCode Go、DeepSeek 余额以及自定义 `usage_url`；其余账号需配置周期预算，否则按免费/未计量处理。

</details>

<details>
<summary><strong>Do I need to restart after changing an Agent integration? / 接入 Agent 后需要重启吗？</strong></summary>

It depends on the client: Claude Code reads the updated environment quickly; Codex, Claude Desktop and Antigravity generally need a full restart. The Agent page shows the current integration status and can re-write the config. / 取决于客户端：Claude Code 通常立即生效，Codex / Claude Desktop / Antigravity 通常需完全重启；Agent 页面可重新写入配置。

</details>

<details>
<summary><strong>How do I run tests? / 如何运行测试？</strong></summary>

```bash
cargo test --no-default-features   # CLI/library and all tests (faster)
cargo test                         # with desktop feature
```

The current verified baseline is 71 unit tests + 72 integration tests = 143 tests passing.

</details>

## Contributing / 贡献

Issues and pull requests are welcome. Please keep changes scoped, run the relevant tests, and update the README when behavior changes. / 欢迎提交 issue 与 PR；请保持改动聚焦，运行相关测试，并在行为变化时同步更新 README。

## License / 许可证

MIT © 2026 FrontierTools
