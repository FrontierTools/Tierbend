<p align="center">
  <img src="assets/brand/Tierbend.png" alt="Tierbend" width="112">
</p>

<h1 align="center">Tierbend</h1>

<h2 align="center">Frontier intelligence. Open-model costs.</h2>

<p align="center">
  <strong>Keep the flagship in command. Put affordable models to work.</strong>
</p>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="#how-to-use">Quick start</a> ·
  <a href="#easyharness-tierbend">Agent workflow</a> ·
  <a href="LICENSE">MIT License</a>
</p>

---

## One frontier model. An entire crew.

A flagship model is remarkably good at understanding intent, making decisions and navigating a large codebase. It need not spend its scarce tokens on every file edit, test or routine fix.

Tierbend is a self-hosted model gateway built for that division of labor. Keep the official model as the lead agent, bring subscription-backed coding models into the same native agent workflow, and let Tierbend distribute requests across the available accounts.

### 1 : 10+

**Official-model tokens : subscription-pool tokens**

<table>
<tr><td>GPT-6.3 · official ChatGPT</td><td>█</td></tr>
<tr><td>DeepSeek V4.1 Flash · OpenCode Go</td><td>██████████+</td></tr>
</table>

In the author's development workflow, the subscription pool has consumed more than ten times as many tokens as the official model. In other words, over 90% of the combined token volume went to the pool.

No second coding agent to babysit. GPT-6.3 remains the native Codex lead; DeepSeek V4.1 Flash runs as its native subagents.

The figures above describe an observed token ratio reported by the project author, not a benchmark or a claim of 90% monetary savings. Actual results depend on workload, account quotas, model pricing and agent behavior.

## How it works

```mermaid
flowchart TD
    U[Developer] --> A[Codex · Lead agent]
    A --> T[Local Tierbend gateway]
    T -->|Official model| O[ChatGPT backend]
    A -->|Native subagents| S[Execution / Review]
    S --> T
    T -->|Pool model| P[Quota-aware requests]
    P --> G1[OpenCode Go · Account 1]
    P --> G2[OpenCode Go · Account 2]
    P --> G3[Other configured accounts]
    S -->|Results and evidence| A
```

The gateway routes requests. The lead agent decides what to delegate. Pool accounts are selected according to their quota windows, concurrency and availability. Native official-model requests remain on the official backend.

### What's inside

- **One endpoint, many models.** OpenAI Responses, Chat Completions and Anthropic Messages, from one gateway.
- **Subscription-aware pooling.** Multiple accounts, usage-window tracking (5-hour, weekly and monthly where supported), cooldowns, failover and concurrency controls.
- **Native agent integration.** Codex, Claude Code, OpenCode, ZCode and more. Eighteen integration manifests are included; Claude Desktop and Antigravity are experimental.
- **Inspect every request.** Actual model, account, token usage, retry history, latency, quota and estimated cost.
- **Local-first.** Windows desktop with tray and console, or a headless Docker service. Integration configuration can be previewed and backed up before applying changes.

## How to use

### 1. Run Tierbend

Download the Windows installer or portable package from [Releases](https://github.com/FrontierTools/Tierbend/releases), or build from source.

**Windows**

Requires Rust, Windows build prerequisites and WebView2 (normally included in Windows 11).

```powershell
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
cargo build --release
.\target\release\tierbend.exe
```

Releases provide the Windows installer `Tierbend_<version>_x64-setup.exe` and the portable package `Tierbend-<version>-portable-win64.zip` (keep `Tierbend.exe` and `WebView2Loader.dll` in the same directory after extraction). To rebuild locally, run `.\scripts\build-desktop.ps1` (requires the Tauri build tooling).

**Docker**

```sh
git clone https://github.com/FrontierTools/Tierbend.git
cd Tierbend
docker compose up -d --build
```

Open `http://localhost:17523/`. Set your own `TIERBEND_CLIENT_KEY` and `TIERBEND_DASHBOARD_TOKEN` before startup, or retrieve the automatically generated credentials locally:

```sh
docker exec tierbend cat /data/.tierbend/secrets.json
```

Use the dashboard token to sign in and the client key to authenticate model requests. Keep both private and restrict network access to the service.

### 2. Add the model pool

In **Providers**, add OpenCode Go, enter the account's API key, and select DeepSeek V4.1 Flash. Add more authorized accounts to the pool if needed.

Set concurrency limits appropriate to each account. Tierbend can query supported live quotas, track the configured budget windows and distribute pool requests accordingly.

### 3. Keep Codex on the official main model

This is the recommended starting configuration:

| Role | Model | Channel |
| :--- | :--- | :--- |
| Lead / planning / arbitration | GPT-6.3 | Official ChatGPT login |
| Implementation | DeepSeek V4.1 Flash | OpenCode Go subscription |
| Independent acceptance | DeepSeek V4.1 Flash | OpenCode Go subscription |

1. In **Agent → Codex**, choose the aggregation and the pool model for the default subagent.
2. Enable the integration after reviewing the configuration preview.
3. Restart Codex. Keep the official ChatGPT model selected as the main model.
4. Start a new session and apply the project instructions below.
5. Ask Codex to run a small native subagent task. Open **Usage** and check that the lead request used the official backend and the subagent used the pool.

Tierbend configures the Codex catalog and default subagent model without requiring the main model to become a third-party alias. The official login stays in place. Check account entitlements and client compatibility when selecting models.

### 4. Use any compatible client

| Deployment | Base URL |
| :--- | :--- |
| Windows | `http://127.0.0.1:15723/v1` |
| Docker | `http://127.0.0.1:17523/v1` |

Use the Tierbend client key, not a provider API key, for these gateway endpoints.

Custom aggregations are available at `/agg/{id}/v1`. Select an aggregation in the Agent panel or configure a compatible client manually. To check the service, query `/healthz` on its listening port.

## Easyharness-Tierbend

**Tierbend handles model routing. Easyharness-Tierbend handles the work.**

**The prompt is what makes split scheduling happen.** Tierbend only routes requests; it never silently downgrades a lead-agent request to the subscription pool. Without an explicit division of labor, even a perfectly configured pool can sit idle while the expensive main agent does everything. The prompt must require the lead agent to plan, delegate and arbitrate while implementation runs on native subagents using the configured pool model, so lead requests stay on the official model and subagent requests go to the pool.

Ready-to-use prompt files are included in the repository:

- English: [`prompts/easyharness-tierbend.md`](prompts/easyharness-tierbend.md)
- 简体中文: [`prompts/easyharness-tierbend.zh-CN.md`](prompts/easyharness-tierbend.zh-CN.md)

For Codex, append the following to the project's `AGENTS.md` (or use `~/.codex/AGENTS.md` for a user-wide workflow). Preserve existing project rules; if multiple tools share a repository, keep their global workflow instructions separate from shared project facts.

<details>
<summary><strong>Copy the project instructions (same as prompts/easyharness-tierbend.md)</strong></summary>

```markdown
# Easyharness-Tierbend

- The lead agent owns intent, scope, planning, task assignment and final decisions.
  Delegate implementation to native subagents using the configured pool model.
- Start from the project map (`AGENTS.md` or the module entry point) and route to
  the smallest relevant file set. Do not open with a repository-wide scan or an
  unrelated global review.
- Give each task a goal, boundary, deliverable and verifiable acceptance criteria.
  Let the executor decide how to implement it. Reserve frontier reasoning for
  material design decisions, blockers and disputed results.
- Executors own implementation, self-checks and corrections. Independent acceptance
  agents inspect evidence against the original task criteria when the change warrants
  independent review. The lead resolves exceptions; it does not repeat routine work.
- Match context, reasoning and verification depth to the task, not the size of the
  repository. Small reversible changes need only scoped execution and targeted checks.
- Keep shared project facts and consequential decisions in the existing project memory.
  Avoid duplicate ledgers and repetitive reporting. Stop once acceptance is met.
```

</details>

The lead defines the problem, the execution agent produces the artifact, and a separate acceptance agent checks consequential changes. Fixes are delegated back for targeted re-verification. This is a workflow, not a hidden automatic model-selection policy; Tierbend does not silently turn a lead request into a cheap-model request.

## Measure the work, not the hype

The **Usage** view shows which model handled each request, pool quota progress and estimated API cost. Use it to compare actual task completion, retries, token distribution and subscription consumption.

The 1:10+ ratio is a starting observation. The metric that matters is the cost of accepted work.

## Notes

- Provider accounts, credentials and subscription eligibility are the user's responsibility. Tierbend does not provide paid model access.
- Data directory: `%APPDATA%\Tierbend\` on Windows; `/data` in Docker. Protect keys, configuration, backups and request databases.
- Presets and integrations vary in verification status. See [provider presets](assets/config/presets.yaml) and [agent manifests](assets/agents/) before using a new channel.
- Collaboration prompt files live in [`prompts/`](prompts/) (Easyharness-Tierbend, in Chinese and English).
- Report issues with redacted diagnostics. Test changes with `cargo test --no-default-features`.

MIT · [FrontierTools](https://github.com/FrontierTools)

**Bend the tier.**
