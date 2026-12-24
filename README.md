<p align="center">
  <img src="assets/brand/Tierbend.png" alt="Tierbend" width="112">
</p>

<h1 align="center">Tierbend</h1>

<h2 align="center">Frontier intelligence. Open-model costs.</h2>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="#how-to-use">Quick start</a> ·
  <a href="#easyharness-tierbend">Agent workflow</a> ·
  <a href="LICENSE">MIT License</a>
</p>

---

## Everything has its price. Only cheap tokens are valuable tokens.

**Tierbend — Break the cost barrier. Bring frontier intelligence to everyday work.**

Tierbend is a local model gateway that brings frontier and affordable models into the same agent workflow. Keep the best intelligence in command, and put subscription capacity to work.

## In practice: 1 : 10+

**Official-model tokens : subscription-pool tokens**

In real development work, GPT-6.3 serves as the lead agent while DeepSeek V4.1 Flash (OpenCode Go subscription) powers its subagents. The subscription pool has processed more than ten times the official model's token volume.

<p align="center">
  <img src="assets/tierbend-usage.png" alt="Tierbend usage dashboard showing 91% aggregation usage" width="100%">
</p>

<p align="center"><sub>Actual Tierbend usage · 91% of the displayed Codex-filtered token volume was handled by the aggregation pool. This is a token ratio, not a measured reduction in spending.</sub></p>

| Role | Model | Responsibility |
| :--- | :--- | :--- |
| Lead agent | GPT-6.3 | Planning, decisions, arbitration |
| Execution agent | DeepSeek V4.1 Flash | Implementation, self-checks, fixes |
| Acceptance agent | DeepSeek V4.1 Flash | Independent review, re-verification |

This is a recommended pairing, not a requirement. Choose supported models and plans according to the task and budget.

## How Tierbend works

```mermaid
flowchart TD
    U[Developer] --> A[Main Agent · Frontier model]
    A --> T[Tierbend · Local gateway]
    T -->|Official route| O[Official model backend]
    A -->|Delegate tasks| S[Subagents · Execution / Review]
    S --> T
    T -->|Pool route| P[Quota-aware scheduling]
    P --> G1[Open-model subscription A]
    P --> G2[Open-model subscription B]
    P --> G3[Other subscriptions / APIs]
    S -->|Deliverables and evidence| A
```

The lead agent decides who does the work. Tierbend decides which account serves each pool request. Where official passthrough is supported, the official model remains on its original channel, outside pool scheduling.

- **Unified API:** OpenAI Responses, Chat Completions and Anthropic Messages, across multiple providers, models and accounts.
- **Quota-aware scheduling:** Select accounts according to quota windows, usage progress, concurrency and availability, with rate limiting, cooldowns and failover. Make better use of the subscriptions already paid for.
- **Agent integrations:** Eighteen configuration manifests, including Codex, Claude Code, OpenCode and ZCode. Preview configuration changes, back up and restore as needed. Claude Desktop and Antigravity integrations are experimental.
- **Claude Code / Claude Desktop Tierbend mode (v0.3.43):** Built-in official Claude models stay visible and are forwarded transparently to Anthropic through the local loopback gateway; aggregation pool models are appended under independent ids (`tb-claude-<alias>[1m]` for Claude Code, `claude-fable-tb-<6 digits>` for Claude Desktop, labelled `provider / model`) and scheduled through the pool. Claude Code subagents default to the pool model (`CLAUDE_CODE_SUBAGENT_MODEL` + `CLAUDE_CODE_SUBAGENT_MODEL_FORCE`); Claude Desktop subagents follow the main model and cannot be bound separately. Tierbend never stores, refreshes or manages Anthropic credentials: official requests only read the local `~/.claude/.credentials.json` access token in memory for that single request (no disk write, no logging). Without it the gateway returns 401 and never falls back to the pool. Official forwarding is allowed only when the server listens on loopback (`127.0.0.1` / `localhost` / `::1`); otherwise it returns 403. Claude Desktop changes take effect only after a full restart.
- **Usage visibility:** Inspect the actual model, provider, token volume, quota progress, retry history and estimated cost.

## How to use

### 01 / Run Tierbend

**Windows desktop**

Requires Rust, Windows build prerequisites and WebView2 (normally included in Windows 11).

```powershell
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
cargo build --release
.\target\release\tierbend.exe
```

For an installer or portable package, run `.\scripts\build-desktop.ps1` (requires the Tauri build tooling). Prebuilt packages can be installed from [Releases](https://github.com/FrontierTools/Tierbend/releases) when published.

**Docker**

```sh
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
docker compose up -d --build
```

Open `http://localhost:17523/` in a browser.

Set `TIERBEND_CLIENT_KEY` and `TIERBEND_DASHBOARD_TOKEN` before startup, or retrieve the automatically generated credentials locally:

```sh
docker exec tierbend cat /data/.tierbend/secrets.json
```

The dashboard token grants access to the console; the client key authenticates model requests. Keep both private and restrict network access to the service.

### 02 / Add providers

In **Providers**, select a preset, enter the API key and enable the required models. Add authorized accounts from existing subscriptions and set appropriate concurrency limits.

Tierbend queries live quotas where supported. Other channels can use configured periodic budgets. Create separate model pools in **Aggregations**.

### 03 / Connect an agent

Using Codex with an official lead and pooled subagents as an example:

1. Add OpenCode Go and enable DeepSeek V4.1 Flash.
2. Open **Agent → Codex**, select the aggregation and default subagent model, then preview and enable the integration.
3. Restart Codex and select GPT-6.3 as the main model, keeping the official ChatGPT login.
4. Start a new session with the Easyharness-Tierbend project instructions below.
5. Delegate a small native subagent task. In **Usage**, verify that the lead uses the official channel and the subagent uses the pool.

Other supported agents can be configured directly in the integration panel without manually editing their configuration files.

<details>
<summary><strong>Connect a compatible client manually</strong></summary>

| Deployment | Base URL |
| :--- | :--- |
| Windows | `http://127.0.0.1:15723/v1` |
| Docker | `http://127.0.0.1:17523/v1` |

Standard API clients authenticate using the Tierbend client key, not an upstream provider's API key. Custom aggregations are exposed at `/agg/{id}/v1`.

Check service status via `/healthz` on the corresponding port.

</details>

## Easyharness-Tierbend

**Tierbend routes models. Easyharness-Tierbend divides the work.**

Connecting multiple models does not make them collaborate. If the lead agent still does everything, the subscription pool stays idle.

Append the following instructions to the project's `AGENTS.md`, or put them in `~/.codex/AGENTS.md` as a user-wide Codex workflow. Preserve existing project rules. When multiple agent clients share a repository, keep client-specific workflows separate from shared project facts.

<details>
<summary><strong>Copy project instructions</strong></summary>

```markdown
# Easyharness-Tierbend

- The lead agent owns intent, planning, task delegation and final decisions. Delegate implementation to native subagents using the configured subscription-pool model.
- Define each task's goal, scope, deliverables and verifiable acceptance criteria without prescribing the implementation. Escalate major design decisions, blockers and disputed results to the lead.
- Execution agents own implementation, self-checks and fixes. Changes requiring independent acceptance are reviewed by a separate subagent against the original criteria. The executor fixes defects for re-verification; the lead does not repeat routine work.
- Match reasoning depth, context and verification scope to the task, not the size of the repository. Small reversible tasks need only scoped implementation and targeted verification.
- Write significant changes and key decisions back to existing project memory. Avoid duplicate records and repetitive reporting. Deliver once acceptance criteria are met.
```

</details>

The lead defines the problem, the executor delivers the work, and the acceptance agent checks the evidence. Tierbend routes model requests; it neither makes task-level decisions nor silently downgrades the lead model.

## Notes

- Tierbend does not supply model credits or subscriptions. Use authorized provider accounts and plans.
- Claude Code / Claude Desktop official passthrough uses the local Claude login token read-only per request; Tierbend does not save, refresh or manage that credential. Claude Desktop subagents follow the main model; fully restart Claude Desktop after enabling Tierbend mode.
- Data directories: `%APPDATA%\Tierbend\` on Windows; `/data` in Docker. Protect credentials, configuration backups and request databases.
- [Provider presets](assets/config/presets.yaml) · [Agent manifests](assets/agents/) · [Issues](https://github.com/FrontierTools/Tierbend/issues)
- Collaboration prompt files: [`prompts/easyharness-tierbend.md`](prompts/easyharness-tierbend.md) · [`prompts/easyharness-tierbend.zh-CN.md`](prompts/easyharness-tierbend.zh-CN.md)
- Contributions are welcome. Run tests with `cargo test --no-default-features` and redact diagnostic data before sharing.

MIT · [FrontierTools](https://github.com/FrontierTools)

**Bend the tier.**
