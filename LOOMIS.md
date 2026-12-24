# LOOMIS.md

This file provides guidance to the Loomis agent when working with code
in this repository.

## Image input

Use the sibling agent_oxide checkout with MessageContent and structured
PendingHints::push. Only loomis-core imports agent_oxide. Stage screenshots
and explicit /image arguments in the TUI paste store. Keep binary sources
out of text history, previews, profile synthesis and titles. The conversation
client selects deepseek-flash while the outgoing history contains images.
JSONL retains sources in plaintext.

## JSONL sessions

Keep command dispatch in `runtime/sessions.rs`. The scheduler in
`runtime/sessions/schedule.rs` drains runs before handoff and queues idle
edits in arrival order. `transition.rs` validates saved state before a
switch and checks the active ID after it. `actions.rs` handles skill edits
and local shell commands.

During startup, `app/definitions.rs` discovers definitions and resolves child
permissions against the parent tools built by `app/registry.rs`. Construct
all child tools before registering any of them. Keep the prompt and the UI
on the same sorted tool list. `hooks/profile_hook/synthesis.rs` owns the
bounded model request and partial profile merge. Omitted fields preserve
existing preferences. Never log model response bodies.

Await `Runtime::build` and `shutdown_and_wait` after terminal cleanup.
The driver in `runtime/sessions.rs` owns one exclusive writer under
`.loomis/threads/<uuid>.jsonl`. The TUI polls `SessionNotice` for confirmed
save, skill, list and switch outcomes. `/save` waits for prior writes.
`/rename` changes metadata. `/clear` retires the active context while keeping
history. `/new` creates a separate session. `/resume` accepts a UUID.
Start directly with `loomis --resume <UUID>` or `CoreConfig::resume`.
Never replay unresolved tool side effects. Loomis uses
full plaintext bodies. Masked evaluation archives cannot resume.

Use read-only snapshots and `AgentHook::before_llm_call` for dynamic prompts.
Rebuild skill, todo and plan state from the selected context. Queue local
shell commands until the active run finishes, and drain approvals, tool work
and terminal commits before a switch. Never write legacy snapshot files.
This checkout requires the sibling ToolContext and HookContext APIs.
The runtime passes its reply router to EngineContext. Approval hooks and tool
methods receive the same per-call ToolContext. Use `ctx.request_intervention(...).await` inside the approval hook or progress stream
so cancellation releases the waiter and replay retains the decision.
Run and model hooks take a final &mut HookContext<'_>. Use ctx.generate(request).await
for automatic usage tracking. Compaction and profile synthesis reuse the main
client with the Flash model. Use hook_with_client to override one provider.
Check the sibling Cargo patch with `cargo tree -i agent_oxide` before testing.

## Build & Test

```bash
cargo build                        # debug build
cargo build --release              # release build
cargo test --all                   # all tests (workspace = loomis-core + loomis)
cargo test -p loomis-core <name>   # core tests (tools/hooks/profile/runtime) by name substring
cargo test -p loomis <name>        # TUI tests by name substring
cargo clippy --all                 # lint
cargo run -p loomis                # launch the TUI
```

For framework tests, cd into the sibling `agent_oxide/` repo and run
`cargo test` — see `AGENT_OXIDE.md` there.

Set `DEEPSEEK_API` in `.env` before running — `dotenvy` loads it at startup.
See `.env.example` for all supported env vars (`BASE_URL`, `DEFAULT_PRO_MODEL`,
`DEFAULT_FLASH_MODEL`).

Tests are **inline** (`#[cfg(test)] mod tests { ... }`) co-located with source
— no separate `tests/` directories.

Commit messages follow the existing conventional style. Do **not** append
`Co-Authored-By` trailers or other attribution lines — the user owns these
commits.

## Architecture

**Rust agent application** (Rust 2024 edition, Tokio async). Cargo workspace
with `members = ["crates/*", "bins/*"]`, two layers:

- **`crates/loomis-core`** — the UI-agnostic agent core: concrete tools,
  hooks, sandbox wiring, persistence, and the `Runtime` driver. Frontends
  (TUI today, WebUI/GUI later) interact with it only through the `Runtime`
  façade — `RuntimeCommand`s into a driver task, `AgentEvent`s out, and sync
  façade methods (`classify_shell`, `approve_plan`, …). The
  framework is the **`agent_oxide`** crate from crates.io — a single
  umbrella crate (`agent_oxide = "0.10.0"` in `crates/loomis-core/Cargo.toml`)
  whose source lives in the sibling `agent_oxide/` repo.
- **`bins/loomis`** — the TUI, a pure binary. Depends only on `loomis-core`;
  its agent_oxide dependency was deleted so the compiler enforces that the
  TUI never touches the framework directly.

**Rust edition**: Uses Rust 2024 with native async fn in traits (RPITIT).
Use native RPITIT for generic providers. For dynamically dispatched hooks,
use `#[agent_oxide::async_trait]` when overriding async methods.

### Workspace structure

```text
loomis/                        # this repo — the application
├── Cargo.toml                 # [workspace] — members = ["crates/*", "bins/*"]
├── crates/loomis-core/        # Agent core — UI-agnostic, depends on agent_oxide
│   ├── Cargo.toml             # agent_oxide = "0.10.0" (crates.io) + tokio/serde/schemars/…
│   ├── prompts/               # system.md, plan_mode.md, init.md (include_str!-ed)
│   ├── skills/                # skill-generator.md (seeded on first run)
│   ├── subagents/             # investigator.md (seeded on first run)
│   └── src/
│       ├── lib.rs             # Public façade: Runtime + UI-agnostic re-exports
│       ├── runtime.rs         # Runtime/RuntimeCommand/UiState + driver task
│       ├── config.rs          # CoreConfig — build options for Runtime::build
│       ├── app.rs             # Private assembly (tools + hooks + sandbox wiring)
│       ├── hooks/             # shell_context, plan_mode, profile, system_prompt, todo hooks
│       ├── tools/             # read/write/edit/shell/glob/grep/ls/… 12 tools (+ framework SkillTool + subagent tools)
│       ├── shell_util.rs      # Shared shell output formatting (ShellTool + !command)
│       └── user_shell.rs      # !command execution via ShellRunner (30s watchdog)
├── bins/loomis/               # Pure binary — TUI only, no agent_oxide
│   ├── Cargo.toml             # loomis-core + TUI deps (ratatui/crossterm/…)
│   └── src/
│       ├── main.rs            # dotenv/tracing/panic-hook → Runtime::build → tui::run
│       └── tui/               # Event loop, state, keyboard and rendering
└── docs/                      # App docs (API payload examples; framework guides live in agent_oxide/docs/)
agent_oxide/                   # sibling repo — the framework (open source)
├── Cargo.toml                 # [package] agent_oxide + [workspace] agent_oxide-macros
├── src/                       # Single crate — core/ + extensions/ modules
│   ├── core/                  # provider, deepseek, memory, tools, engine, util,
│   │                          # events, observability, persistence
│   └── extensions/            # agent_kit, compact,
│                              # sandbox, skills, subagent
├── agent_oxide-macros/        # Proc macros — #[derive(Agent)], #[agent_impl], #[tool]
└── docs/                      # Framework guides (beginner, senior, sandbox-architecture, agent-kit)
```

### Dependency graph

```text
bins/loomis ──────→ loomis-core ──────→ agent_oxide = "0.10.0" (crates.io)
                                       (single umbrella crate)
                                           ↑
agent_oxide/                        (framework internals — see AGENT_OXIDE.md
                                    for the core/ → extensions/ module layout)
```

`bins/loomis` never imports `agent_oxide` directly — all framework types
reach the TUI via `loomis_core` re-exports and the `Runtime` façade.

## Key patterns

### `LLMClient` trait
Abstraction over LLM providers. Uses Rust 2024 native async fn (NOT
`#[async_trait]`). `DeepSeekClient` is the reference implementation.

### `Tool` trait
The synchronous entry returns a `ProgressStream`. Await UI replies inside
the stream. Send zero or more `Progress::InProgress` updates followed by one
`Progress::Done` or `Progress::Failed`.

### `#[tool]` proc macro
Annotate a struct with `#[tool(name = "...", description = "...", args = ArgsType)]`.
Generates `Tool` trait impl — the struct must define an inherent
`execute_stream(&self, args: ArgsType, ctx: &ToolContext) -> Result<ProgressStream, ToolError>`.
JSON Schema is lazily generated from `ArgsType` via `schemars`.

### `AgentHook` trait — 10 lifecycle callbacks
All have default no-ops. Naming convention:

| Prefix | Meaning |
| --- | --- |
| `on_<event>` | Pure notification — cannot intervene |
| `before_<action>` | Can intervene — return `Err` to block |
| `after_<action>` | Observe results or edit history after a model reply |

Callbacks (all receive `session_id: &str`):
- `on_run_start(&str, user_input: &str, memory: &SharedMemory, ctx: &mut HookContext<'_>)`
- `on_run_finish(&str, outcome: &RunOutcome, memory: &SharedMemory, ctx: &mut HookContext<'_>)`
- `on_step_start(&str, step: usize, max_steps: usize)`
- `before_llm_call(&str, memory: &Memory, ctx: &mut HookContext<'_>)`
- `after_llm_call(&str, response: &Message, memory: &Memory, ctx: &mut HookContext<'_>)`
- `on_llm_retry(&str, attempt: usize)`
- `on_llm_end(&str, response: &Message)`
- `on_llm_error(&str, error: &ProviderError, attempt: usize, will_retry: bool)`
- `async fn before_tool_call(&self, session_id: &str, tool_call: &ToolCall, ctx: &ToolContext) -> Result<(), AgentError>`
- `on_tool_finish(&str, tool_call: &ToolCall, outcome: ToolOutcome<'_>)`

The engine awaits `on_run_start`, `before_llm_call`, `after_llm_call`, `before_tool_call`
and `on_run_finish`. Release lock guards before awaiting I/O. Profile statistics
distinguish success, failure, rejection and pre-dispatch aborts. Legacy profiles
default to zero aborts. The agent loop runs in a dedicated tokio task (the
`loomis_core` driver), separate from the TUI thread.

### `AgentEvent` stream
Single `mpsc::unbounded_channel`. Variants:

| Event | When |
| --- | --- |
| `RunStarted { session_id, user_input }` | New task begins |
| `Token(String)` / `ReasoningToken(String)` | LLM output streaming |
| `ToolCallStart { id, name }` | Tool name known before args |
| `ToolCall { id, name, arguments, origin }` | Before tool execution |
| `ToolSuccessful { id, name, output }` | Tool completed |
| `ToolRejected { id, name, reason }` | Hook blocked tool |
| `ToolFailure { id, name, error }` | Tool execution failed |
| `ToolProgress { id, name, message }` | Real-time progress |
| `InterventionRequired(InterventionRequest)` | Hook needs user decision |
| `RunCompleted { answer }` | Success |
| `RunFailed { error }` | Error |
| `Cancelled` | User cancelled |
| `Done` | Sentinel — always last |

`CallOrigin::Llm` vs `CallOrigin::User` distinguishes LLM tool calls from
user `!command` invocations.

### `AgentBuilder` vs `EngineContextBuilder`
- `Agent::builder(client, model)` — simple API: auto-creates Memory, seeds
  system prompt, collects tools into ToolRegistry.
- `EngineContext::builder(client, memory, tools, model)` — advanced API:
  supply Memory and ToolRegistry explicitly, configure hooks, max_steps,
  max_retries, streaming, pending_hints.

### Two-tier compaction (compact module)

1. **MicroCompact** — `hooks/compact.rs` selects `read`, `shell`, `grep`,
   `glob`, `edit`, `write` and `ls` and provides descriptions via `with_formatter`.
   The hook keeps the most recent 15 eligible outputs across all tools.
   Older results receive placeholder revisions with a generic fallback.
2. **MacroCompact** — `before_llm_call` checks `prompt_tokens` from the last
   `Usage` against a token threshold (default 1,000,000 tokens); when over,
   snapshots old non-System messages (keeping last N), calls a compact model
   for summarisation using `.await`, inserts summary as System message.

### Sandbox (defense in depth)

| Layer | Component | Role |
| --- | --- | --- |
| 1 | `WorkspaceFs` | Path sandbox — canonicalization, file-size caps, extension blocklist, hidden-file protection, binary detection, TOCTOU re-check; read-only roots (`filesystem.read_only_paths`, new configs include the local Cargo registry cache when available) are readable via `read`/`ls`/`glob`/`grep` but never writable |
| 2 | `ShellFilter` | Command classification — auto-approve (prefixes: `git`, `cargo`, `npm`, `node`, `python`, etc.), deny (patterns: `rm -rf /`, `sudo`), prompt user for rest |
| 3 | `SandboxHook` | Orchestrator — checks quotas, classifies commands, prompts user via `InterventionRequired`, logs to `AuditLogger`. Uses `ResponseRouter` for async approval |
| 4 | `EnvSanitizer` | Clears dangerous env vars before spawning child processes |
| 5 | Watchdog | Kills process tree on timeout (`taskkill /F /T` on Windows) |

Config: `.loomis/config.toml` → `SandboxConfig` (safe defaults if missing).
Shell output is capped at **100 KB**.

### Observability

The UI reads a coherent `RunMetrics` snapshot. It distinguishes logical
calls, retries, executions and denials. The token total includes child
and auxiliary usage once. `+?` indicates missing usage. The engine sends
confirmed events to `TracingObserver` separately for structured logging.

### Plan Mode (read-only research & planning)
Toggled via `/plan`. `PlanModeHook` runs at position 4 (after `SkillHook`) —
`before_tool_call` blocks write/edit/shell (except `.loomis/plan.md`).
Allowed tools: `read`,
`ls`, `glob`, `grep`, `calculator`, `ask_user_question`, `todo`, read-only
subagent tools (subagents whose declared tool set is a subset of
read/ls/glob/grep/calculator), `enter_plan_mode`, `exit_plan_mode`, `write`
(only to `.loomis/plan.md`). On `/approve` or `exit_plan_mode` approval, the
plan is archived to `.loomis/plan/<summary>.md` so past plans are never
overwritten. `/approve` exits plan mode.

### Markdown definition loading

Generate skill and subagent descriptions with `description: >-` followed by
two-space-indented lines. Ordinary YAML strings remain supported. The
framework retries an unquoted colon in a plain description in memory and
warns about possible Rust attributes lost to YAML comments. Other invalid
definitions are skipped. Forward discovery diagnostics after the initial
session opens through `SessionNotice::StartupDiagnostic`. Keep these messages
out of session history and model prompts.

### Skills system
Skills provide reusable domain knowledge and specialized instructions as
System messages. Three components work together:

| Component | Crate | Role |
| --- | --- | --- |
| `SkillRegistry` | agent_oxide `skills` | Discover + parse `.md` skill files (YAML frontmatter + body) from skill directories |
| `SkillTool` | agent_oxide `skills` | Tool (`name = "skill"`) — loaded as System message, gives the agent the skill's instructions |
| `SkillHook` | agent_oxide `skills` | Maintains `[SKILL]` System messages in memory, synced with `ActiveSkills` |

Skill files live in `<workspace>/.loomis/skills/` and `~/.loomis/skills/`
(discovered at startup, listed in the system prompt via
`SkillRegistry::system_prompt_section()`). The `/skill <name>` slash command
loads a skill manually (via `Runtime::load_skill`). `ActiveSkills`
(`Arc<RwLock<HashMap<String, String>>>`) is shared between the frontend,
SkillTool, and SkillHook.

### Subagents (Markdown-defined, agent_oxide 0.7.0)

Subagent tools are fully driven by Markdown definitions (YAML frontmatter +
body; Claude Code `agents/*.md` style) discovered at startup from
`<workspace>/.loomis/subagents/` and `~/.loomis/subagents/` (later paths
override earlier ones). Each definition becomes one tool named after its
`name` field (fields: `name`/`description` required; `model`, `tools`,
`max_steps`, `max_retries`, `streaming`, `timeout_secs`,
`inherit_context_messages` optional). Definitions without `model` fall back
to the flash model. On first run, `subagents/investigator.md` is seeded —
a read-only investigator (tools: read/ls/glob/grep/calculator) equivalent to
the pre-0.7.0 `task` tool. In plan mode, only subagents whose declared tool
set is a subset of the plan-mode allowlist are callable (declarations naming
write/edit/shell are blocked — subagent-internal calls bypass the parent
hook).

### Profile system
`ProfileHook` builds a user profile across sessions and injects a `[PROFILE]`
System message at the tail of the System block (via `insert_before_history`,
never at index 0 — a front-of-request insert would invalidate the
prompt-cache prefix) into every LLM call. Two-tier design:

1. **Real-time** (zero-token): language detection from user input (CJK heuristic),
   per-tool invocation counters, session count + timestamp.
2. **LLM synthesis** (every 5 sessions): uses a cheap flash model to analyze
   recent conversation context and extract preferences, avoidances, expertise
   signals, coding conventions, verbosity, and language preference.

Profile is persisted to `.loomis/profile.json` in the workspace. Merging is
conservative — only non-empty synthesis fields overwrite existing values.

### Concrete tools (12 loomis-defined + framework + subagent definitions)

`Calculator`, `Read`, `Edit`, `Write`, `Glob`, `Grep`, `Ls`, `Shell`,
`AskUserQuestion`, `Todo`, `EnterPlanMode`, `ExitPlanMode` (loomis-defined) +
`Skill` (framework `skills::SkillTool`) + one tool per subagent definition
(`.loomis/subagents/*.md`, definition name = tool name; default seed:
`investigator`)

### Concrete hooks (9 total)

`ShellContextHook` (pending local command results),
`SystemPromptHook` (seed prompts with tool list + skill list + subagent list + env context + project rules),
`PlanModeHook` (tool restriction),
`TodoListHook` (sync todo state),
`ProfileHook` (build + inject `[PROFILE]` System message),
`SandboxHook` (security) +
framework hooks: `SkillHook` (skills, syncs active skills to `[SKILL]`
System messages), `MicroCompactHook` + `MacroCompactHook` (compact
module).
Registration order in loomis-core's assembly: shell_context → system_prompt →
skill → plan_mode → profile → micro_compact → macro_compact →
todo_list → sandbox.

### TUI module (`bins/loomis/src/tui/`)

Keep terminal state in `app.rs`, runtime event handling in `app/events.rs`
and mouse selection in `app/selection.rs`. Route keys in `input.rs`.
`input/submission.rs` checks literal command prefixes before dispatch.
`input/sessions.rs` applies confirmed session notices. Compose the frame in
`ui.rs` and keep rendering helpers in `ui/`. Input drawing and cursor
measurement share `ui/editor.rs`'s visual rows.

ratatui + crossterm, pure presentation — no `agent_oxide` imports (the
dependency was deleted from `bins/loomis/Cargo.toml`). Channel topology
(both channel halves live in `loomis_core::Runtime`; the TUI's `App` holds a
`Runtime` clone for slash commands and `!command` classification):

```text
TUI thread                          Driver task (loomis_core::Runtime, tokio::spawn)
─────────                          ──────────────────────────────────────────────
cmd_tx ──────── RuntimeCommand ───→ cmd_rx
agent_rx ←────── AgentEvent ─────── agent_tx
```

**Slash commands**: `/exit`, `/new`, `/plan`, `/approve`, `/clear`, `/save [title]`, `/rename <title>`,
`/resume [UUID]`, `/threads`, `/stats`, `/tools`, `/help`, `/skill <name>`,
`/init`. Session operations go through the Runtime command channel.

**`!command`** The TUI checks approval before sending `RuntimeCommand::RunShell`.
The driver waits for idle, checks hard denials and runs `ShellRunner` locally.
`CallOrigin::User` events are display-only. `ShellContextHook` inserts the
command, status and output as user data before the next prompt. Pending
output is discarded on clear, session change or exit.

### `ResponseRouter`
Maps `request_id` → `tokio::sync::oneshot::Sender<InterventionResponse>`. Multiple components
can need user intervention simultaneously — each registers its own channel.
The frontend routes responses back through `Runtime::respond_intervention`.
