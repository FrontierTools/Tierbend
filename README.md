<p align="center">
  <img src="assets/brand/Tierbend.png" alt="Tierbend" width="112">
</p>

<h1 align="center">Tierbend</h1>
<h2 align="center">Frontier intelligence. Open-model costs.</h2>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="#core-features">Core features</a> ·
  <a href="#tierbend-mode">Tierbend mode</a> ·
  <a href="#how-to-use">Quick start</a> ·
  <a href="LICENSE">MIT License</a>
</p>

---

## Everything has its price. Only cheap tokens are valuable tokens.

**Tierbend — Break the cost barrier. Bring frontier intelligence to everyday work.**

Tierbend is a local API gateway that pools model subscriptions across providers and accounts. Quota-aware routing and native agent integration bring frontier models and affordable subscription models into one workflow.

## Core features

### 01 / Subscription pooling: many plans, one API

Combine API subscriptions from multiple providers and accounts into a single gateway. Use the entire provider pool or create separate aggregations to allocate model resources to different projects and agents.

One endpoint supports OpenAI Responses, Chat Completions and Anthropic Messages. No need for clients to manage every upstream account individually.

### 02 / Quota-aware routing: make every subscription count

Automatically route requests among accounts that serve the requested model, taking remaining quota, time left in the billing window, concurrency and account availability into account.

Supports 5-hour, weekly and monthly windows where available, along with multiple scheduling strategies, rate limits, cooldowns and failover. Avoid exhausting one plan while others remain idle. Inspect actual request routing, quotas, tokens and estimated cost.

### 03 / One-click integration: put the pool to work

Select an aggregation and model in the Agent panel, preview the changes and enable the integration. Tierbend configures the client without manual endpoint or model-catalog editing.

Eighteen integration manifests cover Codex, Claude Code, OpenCode, ZCode and more, with configuration backup and restoration. Clients that support separate lead and subagent models can run Tierbend mode; restart the client where required.

## Tierbend mode

**Frontier models in command. Subscription models at work.**

Spend premium intelligence where it matters most. Keep an official model as the lead agent for understanding intent, planning and final decisions. Delegate implementation and independent acceptance to affordable subscription models.

Lead and subagents collaborate within the same native agent workflow. No separate coding agent to manage.

```mermaid
flowchart TD
    U[Developer] --> A[Main Agent · Frontier model]
    A -->|Official model requests| T[Tierbend · Local gateway]
    A -->|Task delegation| S[Subagents · Execution / Review]
    S -->|Subscription model requests| T
    T -->|Official passthrough| O[Official model backend]
    T -->|Pool routing| P[Quota-aware scheduling]
    P --> G1[Open-model subscription A]
    P --> G2[Open-model subscription B]
    P --> G3[Other subscriptions / APIs]
    S -->|Deliverables and evidence| A
```

The lead agent decides who does the work. Tierbend decides which eligible account handles a request. Official requests stay on the official channel; pool requests use quota-aware scheduling. The lead model is never silently downgraded.

### Agent instructions

**Tierbend routes models. Easyharness-Tierbend divides the work.**

Integration makes models available. Project instructions tell the lead how to delegate. Without active delegation, inexpensive models may remain idle while the lead does everything.

Add [the Easyharness-Tierbend instructions](prompts/easyharness-tierbend.md) to the project's instruction file:

- **Codex**: project-root `AGENTS.md`, or user-wide `~/.codex/AGENTS.md`.
- **Claude Code**: project `CLAUDE.md`.

Preserve existing project constraints and start a new session to load the instructions. Keep client-specific workflows separate when multiple agents share a project. The workflow follows four principles:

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

Full instructions: [`prompts/easyharness-tierbend.md`](prompts/easyharness-tierbend.md) · [`prompts/easyharness-tierbend.zh-CN.md`](prompts/easyharness-tierbend.zh-CN.md).

### In practice: 1 : 10+

**Official-model tokens : subscription-pool tokens**

In actual development work, GPT-6.3 leads while DeepSeek V4.1 Flash (OpenCode Go subscription) powers its subagents. The pool has processed more than ten times the official model's token volume.

<p align="center">
  <img src="assets/tierbend-usage.png" alt="Tierbend usage dashboard showing 91% aggregation usage" width="100%">
</p>

<p align="center"><sub>Actual development usage · 91% aggregation share in the displayed Codex-filtered view. This is a token ratio, not a measured reduction in spending.</sub></p>

| Role | Model | Responsibility |
| :--- | :--- | :--- |
| Lead agent | GPT-6.3 | Planning, decisions, arbitration |
| Execution agent | DeepSeek V4.1 Flash | Implementation, self-checks, fixes |
| Acceptance agent | DeepSeek V4.1 Flash | Independent acceptance, re-verification |

This is a recommended pairing, not a vendor lock-in. Choose models and subscriptions according to their capabilities, budget and client support.

<details>
<summary><strong>Client compatibility and official passthrough</strong></summary>

| Client | Integration capabilities |
| :--- | :--- |
| Codex | Official lead-model passthrough and a default native subagent from the pool |
| Claude Code | Since v0.3.43, official passthrough alongside pool models, with a configurable pooled default subagent |
| Claude Desktop | Since v0.3.43, official and pool models coexist; subagents follow the main model and cannot yet be bound independently |
| OpenCode, ZCode and other clients | Pooled API access through integration manifests; separate lead/subagent models depend on client support |

Claude Code exposes pool aliases as `tb-claude-<alias>[1m]`; its default subagent is configured via `CLAUDE_CODE_SUBAGENT_MODEL` and `CLAUDE_CODE_SUBAGENT_MODEL_FORCE`. Since v0.3.44, the integration also injects `ANTHROPIC_DEFAULT_HAIKU_MODEL`, `ANTHROPIC_DEFAULT_SONNET_MODEL`, `ANTHROPIC_DEFAULT_OPUS_MODEL`, `ANTHROPIC_DEFAULT_FABLE_MODEL` and `ANTHROPIC_SMALL_FAST_MODEL`, all pointing to the selected pool model ID. The main model is not forced via `ANTHROPIC_MODEL`; select an explicit official model for the lead rather than a remapped shorthand alias. After upgrading, reapply the Claude Code integration and verify the actual lead/subagent routes in a new session.

Claude Desktop exposes aliases as `claude-fable-tb-<six digits>`, displayed as provider / model, and requires a full restart after configuration changes.

Official Claude passthrough is allowed only on a loopback listener. Per request, Tierbend reads the local accessToken from `~/.claude/.credentials.json` for official forwarding without saving, refreshing or logging it. Missing credentials return 401; a non-loopback listener returns 403. Neither condition falls back to the pool. Claude Desktop and Antigravity integrations are experimental.

</details>

## How to use

### 01 / Download or deploy

Get published builds from [Releases](https://github.com/FrontierTools/Tierbend/releases), or build directly from source.

**Windows desktop** (requires Rust, Windows build prerequisites and WebView2)

```powershell
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
cargo build --release
.\target\release\tierbend.exe
```

To build an installer or portable package, run `.\scripts\build-desktop.ps1` (requires Tauri build tooling).

**Docker**

```sh
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
docker compose up -d --build
```

Open `http://localhost:17523/`. Set `TIERBEND_CLIENT_KEY` and `TIERBEND_DASHBOARD_TOKEN` before startup, or retrieve generated credentials locally:

```sh
docker exec tierbend cat /data/.tierbend/secrets.json
```

The dashboard token grants console access; the client key authenticates API requests. Protect credentials and restrict network access to the service.

### 02 / Pool subscriptions

In **Providers**, add accounts, API keys and models, then configure concurrency and quota windows. Live quota queries are available for supported providers. In **Aggregations**, choose providers and accounts to build a model pool.

### 03 / Connect an agent

Using Codex in Tierbend mode as an example:

1. Add OpenCode Go and enable DeepSeek V4.1 Flash.
2. In **Agent → Codex**, select the aggregation and default subagent model, preview and enable.
3. Restart Codex, select GPT-6.3 as the main model and retain the official ChatGPT login.
4. Start a new session with the Easyharness-Tierbend project instructions.
5. Delegate a native subagent task. In **Usage**, verify that the lead uses the official channel and the subagent uses the subscription pool.

<details>
<summary><strong>Connect a compatible client manually</strong></summary>

| Deployment | Base URL |
| :--- | :--- |
| Windows | `http://127.0.0.1:15723/v1` |
| Docker | `http://127.0.0.1:17523/v1` |

Standard API requests authenticate using the Tierbend client key. Custom aggregations are available at `/agg/{id}/v1`. Health check: `/healthz` on the corresponding port.

</details>

## Notes

- Tierbend does not supply model credits. Use authorized provider accounts and subscriptions, subject to their terms.
- Local data directories: `%APPDATA%\Tierbend\` on Windows; `/data` in Docker. Protect credentials, configuration backups and request databases.
- [Provider presets](assets/config/presets.yaml) · [Agent manifests](assets/agents/) · [Issues](https://github.com/FrontierTools/Tierbend/issues)
- Contributions welcome. Run `cargo test --no-default-features` and redact diagnostic data before sharing.

MIT · [FrontierTools](https://github.com/FrontierTools)

**Bend the tier.**
