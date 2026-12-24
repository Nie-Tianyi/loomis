# AGENTS.md

This file provides guidance to Codex (claude.ai/code) when working with code in this repository.

> `LOOMIS.md` contains overlapping agent-facing guidance; the long-form
> framework developer guides (`beginner-developer-guide.md`,
> `senior-developer-guide.md`, `sandbox-architecture.md`, `agent-kit-guide.md`)
> live in the agent_oxide repo under `docs/`. Keep this file and `LOOMIS.md`
> in sync when architecture changes.
>
> **Repo split (2026-08):** the framework is the **`agent_oxide`** crate
> (published on crates.io, single umbrella crate — `cargo add agent_oxide`),
> developed in the sibling repo at
> `c:/Users/Administrator/RustroverProjects/agent_oxide` (open source, GitHub).
> This repo is the Loomis application only, in two layers: **`loomis-core`**
> (UI-agnostic agent core) and **`bins/loomis`** (the TUI, a pure binary).
> `crates/loomis-core/Cargo.toml` depends on `agent_oxide = "0.10.0"` from
> crates.io; `bins/loomis` depends only on `loomis-core` — never on
> agent_oxide directly. Framework changes happen in the agent_oxide repo,
> then get published and the version bumped here; `AGENT_OXIDE.md` there is
> the library counterpart of this file.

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
cargo run -p loomis                # launch TUI (debug)
cargo run -p loomis --release      # launch TUI (release — recommended)
```

For framework tests, cd into the agent_oxide repo and run `cargo test`.

Tests are **inline** (`#[cfg(test)] mod tests`) co-located with source — there
are no `tests/` directories.

## Git commits

Commit messages follow the existing conventional style (feat/fix/refactor/
docs/chore). Do **not** append `Co-Authored-By` trailers or any other
attribution lines — the user owns these commits.

Environment (loaded via `dotenvy` from `.env`, see `.env.example`):

| Var | Purpose |
| --- | --- |
| `DEEPSEEK_API` | **Required.** DeepSeek API key |
| `BASE_URL` | API base URL (default `https://api.deepseek.com`) |
| `DEFAULT_PRO_MODEL` | Main agent model (default `deepseek-v4-pro`) |
| `DEFAULT_FLASH_MODEL` | Cheap model for compaction/profile synthesis (default `deepseek-v4-flash`) |
| `LOOMIS_LOG` | `tracing` EnvFilter (default `info`); e.g. `agent=debug` |

## Architecture (loomis repo)

**Rust 2024** agent application, Tokio async. Cargo workspace with
`members = ["crates/*", "bins/*"]`, two layers:

- **`crates/loomis-core`** — the UI-agnostic agent core: concrete tools,
  hooks, sandbox wiring, persistence, and the `Runtime` driver. Frontends
  (TUI today, WebUI/GUI later) interact with it only through the `Runtime`
  façade — `RuntimeCommand`s into a driver task, `AgentEvent`s out, and
  sync façade methods (`classify_shell`, `approve_plan`, …).
  The framework is the **`agent_oxide`** crate from crates.io (single
  umbrella crate — `agent_oxide = "0.10.0"` in `crates/loomis-core/Cargo.toml`);
  its source lives in the sibling repo at `../agent_oxide/` — see
  `AGENT_OXIDE.md` there for library architecture (ReAct loop, hooks,
  sandbox, compaction, persistence, skills, agent-kit).
- **`bins/loomis`** — the TUI, a pure binary. Depends only on `loomis-core`
  (its dependency on agent_oxide was deleted so the compiler enforces that
  the TUI never touches the framework directly). All agent logic lives in
  `loomis-core`; this crate is pure presentation + event loop.

Use native RPITIT for generic providers. For dynamically dispatched hooks,
use `#[agent_oxide::async_trait]` when overriding async methods.

### Repo structure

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

Dependency direction: `bins/loomis` → `loomis-core` → `agent_oxide` (from
crates.io, `agent_oxide = "0.10.0"` in `crates/loomis-core/Cargo.toml`).
Nothing in `agent_oxide` depends on this repo. To change framework code,
work in the agent_oxide repo, publish, and bump the version here. To change
agent behavior (tools/hooks/assembly), work in `crates/loomis-core`.

### The ReAct loop (engine)

`Agent::run()` loops: hooks → LLM call (streaming) → tool execution →
observation appended to memory → repeat, until a final answer, `max_steps`
(999 in loomis-core's assembly), or error. The loop runs in a dedicated
tokio task, separate from the TUI thread; they communicate via `AgentEvent`
over a single `mpsc::unbounded_channel`.

Key `AgentEvent` variants: `RunStarted`, `Token`/`ReasoningToken`,
`ToolCallStart`, `ToolCall` (with `CallOrigin::Llm` vs `User`),
`ToolSuccessful`/`ToolRejected`/`ToolFailure`, `ToolProgress`,
`InterventionRequired`, `RunCompleted`, `RunFailed`, `Cancelled`, `Done`
(sentinel, always last).

### Key traits

- **`LLMClient`** (provider): native async fn. `DeepSeekClient` is the
  reference impl.
- **`Tool`** (tools): sync and object-safe. `execute_stream()` returns
  `ProgressStream`. Emit zero or more `Progress::InProgress` updates followed
  by one `Progress::Done` or `Progress::Failed`. Await UI replies inside the stream.
- **`#[tool]` proc macro** (agent-oxide-macros): annotate a struct with
  `#[tool(name = "...", description = "...", args = ArgsType)]`; the struct
  must define an inherent
  `execute_stream(&self, args: ArgsType, ctx: &ToolContext) -> Result<ProgressStream, ToolError>`.
  JSON Schema is lazily derived from `ArgsType` via `schemars`.
- **`AgentHook`** (engine) has 10 callbacks. The engine awaits `on_run_start`,
  `before_llm_call`, `after_llm_call`, `before_tool_call` and `on_run_finish`.
  Release lock guards before awaiting I/O. The synchronous notifications are
  `on_step_start`, `on_llm_retry`, `on_llm_end`, `on_llm_error` and `on_tool_finish`.
  The profile hook counts each terminal outcome once. A pre-dispatch abort
  consumes no quota and is tracked separately from rejections and failures.

### AgentBuilder vs EngineContextBuilder

- `Agent::builder(client, model)` — simple: auto-creates Memory, seeds system
  prompt, collects tools.
- `EngineContext::builder(client, memory, tools, model)` — advanced: supply
  Memory + ToolRegistry, configure hooks, `max_steps`, `max_retries`,
  `streaming`, `pending_hints`. loomis-core uses `EngineContext::from_session` (999 steps,
  3 retries, streaming on).

### Two-tier compaction (compact module)

Both propose edits through `before_llm_call`.

1. **MicroCompact** — `hooks/compact.rs` selects `read`, `shell`, `grep`,
   `glob`, `edit`, `write` and `ls` and provides descriptions via `with_formatter`.
   The hook keeps the most recent 15 eligible outputs across all tools.
   Older results receive placeholder revisions with a generic fallback.
2. **MacroCompact** — checks `prompt_tokens` from the previous response
   (`Memory::last_usage`) against a **token** threshold (default 1,000,000).
   When over: snapshots old non-System messages (keeping last 10), summarises
   them via the flash model using `.await`, inserts the summary
   as a System message.

Key constants in `agent_oxide/src/extensions/compact/`:
`DEFAULT_COMPACT_TOKEN_LIMIT`, `DEFAULT_COMPACT_CHAR_LIMIT`,
`DEFAULT_KEEP_LAST_N`, `DEFAULT_KEEP_RECENT_TOOL_OUTPUTS`.

### Sandbox (5-layer defense)

| Layer | Component (crate) | Role |
| --- | --- | --- |
| 1 | `WorkspaceFs` (sandbox) | Path sandbox — canonicalization, file-size caps, extension blocklist, hidden-file protection, binary detection, TOCTOU re-check; read-only roots (`filesystem.read_only_paths`, new configs include the local Cargo registry cache when available) are readable via `read`/`ls`/`glob`/`grep` but never writable |
| 2 | `ShellFilter` (sandbox) | Command classification — auto-approve prefixes (`git`, `cargo`, …), deny patterns (`rm -rf /`, `sudo`), prompt for rest |
| 3 | `SandboxHook` (sandbox) | Orchestrator — quotas, user prompts via `InterventionRequired` + `ResponseRouter` oneshot replies, audit log to `.loomis/audit.jsonl` |
| 4 | `EnvSanitizer` (sandbox) | Clears dangerous env vars in child processes |
| 5 | `Watchdog` (sandbox) | Kills process tree on timeout (`taskkill /F /T` on Windows) |

Config: `<workspace>/.loomis/config.toml` → `SandboxConfig` (safe defaults if
missing). Shell output is capped at 100 KB.

### Hook registration order (loomis-core assembly, `crates/loomis-core/src/app.rs`)

Hooks run in registration order:

1. `ShellContextHook` inserts pending local output before the prompt.
2. `SystemPromptHook` checks the workspace seed after a clear.
3. `SkillHook` restores named skill instructions.
4. `PlanModeHook` controls tools and the plan prompt.
5. `ProfileHook` maintains the workspace profile.
6. `MicroCompactHook` replaces old tool output revisions.
7. `MacroCompactHook` summarizes complete groups.
8. `TodoListHook` refreshes the task list.
9. `SandboxHook` enforces command policy.

### Plan Mode

`/plan` toggles read-only mode (`PlanModeHook`, position 4). Allowed: `read`,
`ls`, `glob`, `grep`, `calculator`, `ask_user_question`, `todo`,
read-only subagent tools (subagents whose declared tool set is a subset of
read/ls/glob/grep/calculator), `enter_plan_mode`, `exit_plan_mode`, `write`
(only to `.loomis/plan.md`). Blocked: `edit`, `shell`, `write` elsewhere.
`/approve` exits plan mode and archives the plan to
`.loomis/plan/<summary>.md`.

### Markdown definition loading

Generate skill and subagent descriptions with `description: >-` followed by
two-space-indented lines. Ordinary YAML strings remain supported. The
framework retries an unquoted colon in a plain description in memory and
warns about possible Rust attributes lost to YAML comments. Other invalid
definitions are skipped. Forward discovery diagnostics after the initial
session opens through `SessionNotice::StartupDiagnostic`. Keep these messages
out of session history and model prompts.

### Skills

`.md` files (YAML frontmatter + body) discovered at startup from
`<workspace>/.loomis/skills/` and `~/.loomis/skills/`; a `skill-generator.md`
is seeded on first run. Format: `---\nname: my-skill\ndescription: >-\n  Trigger
text\n---\n\n# Body`. Three framework components: `SkillRegistry` (skills
crate, discovery/parse), `SkillTool` (the LLM-facing `skill(name=...)`
tool, writes to `ActiveSkills`), `SkillHook` (injects `[SKILL]` System
messages via remove-then-reinsert). `ActiveSkills`
(`Arc<RwLock<HashMap<String, String>>>`) is shared between frontend,
SkillTool, and SkillHook. `/skill <name>` loads one manually (via
`Runtime::load_skill`). The system prompt lists skills via
`SkillRegistry::system_prompt_section()`.

### User Profiling

`ProfileHook` maintains `<workspace>/.loomis/profile.json` (human-readable,
hand-editable) in two tiers:

1. **Real-time rules** (zero tokens): CJK language detection (sticky once
   `zh-CN`), per-tool call/fail/success counters, session count.
2. **LLM synthesis** (every `SYNTHESIS_INTERVAL = 5` sessions): the flash
   model analyses the last `SYNTHESIS_CONTEXT_SIZE = 10` messages and
   extracts preferences, avoidances, expertise signals, coding conventions,
   verbosity. Merging is conservative — only non-empty fields overwrite.

A `[PROFILE]` System message is injected at the tail of the System block by
`before_llm_call` via `Memory::system_patch`
(remove-then-reinsert, same pattern as SkillHook).

### Other patterns

- **`ResponseRouter`**: maps `request_id` → `tokio::sync::oneshot::Sender<InterventionResponse>`
  so multiple components can await user decisions concurrently; the frontend
  routes responses back through `Runtime::respond_intervention`.
- **`!command`** The TUI checks approval before sending `RuntimeCommand::RunShell`.
The driver waits for idle, checks hard denials and runs `ShellRunner` locally.
`CallOrigin::User` events are display-only. `ShellContextHook` inserts the
command, status and output as user data before the next prompt. Pending
output is discarded on clear, session change or exit.
- **Persistence** uses the session driver described above.
- **Subagent**: Markdown-defined subagents — `*.md` files (YAML frontmatter +
  body) in `<workspace>/.loomis/subagents/` and `~/.loomis/subagents/`, each
  becoming a tool named after its `name` field; `investigator.md` (read-only
  tools: read/ls/glob/grep/calculator) is seeded on first run, equivalent to
  the pre-0.7.0 `task` tool. `model` falls back to the flash model.
- **Observability** — RunMetrics and TracingObserver consume confirmed events.
  The TUI reads a snapshot per frame. Reset counters at session switches.

### Runtime artifacts (`.loomis/` in the workspace)

`config.toml` (sandbox policy), `threads/` (saved conversations),
`plan.md` + `plan/` (plan mode), `profile.json`, `skills/`, `subagents/`
(subagent definitions), `logs/loomis.log`, `audit.jsonl` (sandbox audit).

### TUI (`bins/loomis/src/tui/`)

Keep terminal state in `app.rs`, runtime event handling in `app/events.rs`
and mouse selection in `app/selection.rs`. Route keys in `input.rs`.
`input/submission.rs` checks literal command prefixes before dispatch.
`input/sessions.rs` applies confirmed session notices. Compose the frame in
`ui.rs` and keep rendering helpers in `ui/`. Input drawing and cursor
measurement share `ui/editor.rs`'s visual rows.


ratatui + crossterm, pure presentation. Channels: `RuntimeCommand` over
`cmd_tx → cmd_rx` (UI → driver), `AgentEvent` over `agent_tx → agent_rx`
(driver → UI); both halves live in `loomis_core::Runtime`, and the TUI's
`App` holds a `Runtime` clone for slash commands and `!command`
classification. Keybindings: Enter (submit), Ctrl+C/Esc (cancel), Ctrl+D
(exit), PgUp/PgDown (scroll), Up/Down (history). Slash commands: `/exit`,
`/new`, `/plan`, `/approve`, `/clear`, `/save [title]`, `/rename <title>`, `/resume`, `/threads`,
`/stats`, `/tools`, `/skill <name>`, `/init`, `/help`.

## Production-quality teaching code

Apply these rules to new and changed Rust, including private helpers, macro
templates, examples, tests and benchmarks. Improve older code as it is touched.

1. Name values by role, channel direction, scope and units. Prefer Duration
   for elapsed time and typed IDs, sequence numbers and attempt counters.
2. Use English module docs for ownership, data flow and failure boundaries.
   Document every type, field, variant, trait item, constant and function.
   Explain inputs, outputs, side effects, cancellation, errors and panics.
3. Explain local bindings near their use. Group related bindings and document
   branch rationale, ordering, lock lifetimes, limits and failure invariants.
4. Validate at construction. Propagate recoverable errors with operation,
   identity and source. Avoid unwrap, expect, silent loss and logging bodies
   or credentials. Release synchronous guards before awaiting work.
5. Name tests by scenario and outcome. Explain fixtures and fault injection.
   Show successful use and error handling for public features. Build private
   docs, run doctests and manually review names and comments with each PR.
