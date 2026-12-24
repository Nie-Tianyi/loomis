# 🦀 Loomis

> 本项目依赖开源框架 [agent_oxide](https://github.com/Nie-Tianyi/agent_oxide)（crates.io 发布，`cargo add agent_oxide`）。

<p align="center">
  <img src="https://img.shields.io/badge/Rust-2024%20edition-orange?style=flat-square&logo=rust" alt="Rust 2024">
  <img src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" alt="MIT License">
  <img src="https://img.shields.io/badge/状态-MVP-green?style=flat-square" alt="Status: MVP">
  <img src="https://img.shields.io/badge/DeepSeek-API-4B6BFB?style=flat-square" alt="DeepSeek API">
</p>

<p align="center">
  <em>一个在终端里运行的 AI 编码助手。<br>
  像和同事结对编程一样，让它读代码、改文件、跑命令、搜索项目。</em>
</p>

<p align="center">
  <img src="UIScreenshot.png" alt="Loomis TUI 截图" width="80%">
</p>

---

## Loomis 能做什么

Loomis 是一个运行在终端里的 AI 编程助手。你通过聊天向它提问，它会**自己动手**——读文件、搜代码、编辑、跑命令——然后给你答案。

| 能力 | 说明 |
|------|------|
| 📖 **读文件** | 让 Loomis 查看任意源文件，它会读取并分析内容 |
| ✏️ **改文件** | 精确编辑，按行替换，不会破坏文件结构 |
| 🔍 **搜索代码** | 用 grep 搜内容、glob 搜文件名，比人更快 |
| 🖥️ **跑命令** | 执行 shell 命令（`cargo build`、`git log`、`npm test`……） |
| 📂 **浏览目录** | `ls` 查看项目结构，了解文件布局 |
| 🧮 **计算器** | 随手算数，支持括号和优先级 |
| 🧵 **子任务委派** | 复杂问题自动拆分成子任务，交给专门的小助手去调查 |

Loomis 有工具，它不只是聊天——它真的能干活。

### 安全沙箱

所有操作都在安全的沙箱里运行：

- **文件访问受限** — 只能在你的项目目录里读写，出不去
- **危险命令被拦截** — `rm -rf /`、`sudo`、`shutdown` 等直接拒绝
- **需要你点头** — 不确定安全的命令会弹窗问你，你可以批准或拒绝
- **所有操作可审计** — 一切记录在 `.loomis/audit.jsonl`

---

## 快速开始

### 你需要

- [Rust](https://www.rust-lang.org/tools/install) 工具链
- [DeepSeek API](https://platform.deepseek.com/) 密钥

当前开发版需要支持 `MessageContent` 和图文 `PendingHints::push` 的 `agent_oxide`。请把对应的框架源码放在 Loomis 的同级目录 `../agent_oxide`。在 Loomis 的 `.cargo/config.toml` 中加入以下配置，已有同名配置时直接复用。

```toml
[patch.crates-io]
agent_oxide = { path = "../agent_oxide" }
```

### 三步跑起来

```bash
# 1. 克隆并进入项目，按上文配置本地框架
git clone https://github.com/Nie-Tianyi/loomis.git
cd loomis
# 配置好 .cargo/config.toml 后，确认依赖指向本地目录
cargo tree -i agent_oxide

# 2. 把你的 API 密钥写入 .env
echo 'DEEPSEEK_API=sk-your-key-here' > .env

# 3. 启动
cargo run -p loomis --release
```

看到终端界面后，直接打字开始聊天。Loomis 会实时逐字输出回复。

---

## 使用指南

### 基础操作

| 按键 | 功能 |
|------|------|
| `Enter` | 发送消息 |
| `Ctrl+C` | 取消当前操作 / 退出 |
| `Esc` | 取消 |
| `PgUp` / `PgDown` | 上下滚动对话 |
| `↑` / `↓` | 浏览历史消息 |
| `←` / `→` / `Home` / `End` | 移动光标 |

### 发送图片

截图后按 `Ctrl+V`。如果终端拦截粘贴键，输入 `/image clipboard` 并回车。
也可以输入 `/image "screenshots/login page.png"` 或 `/image https://example.org/chart.png`。
相对路径以工作区为准，支持 JPEG、PNG、GIF 和 WebP。

看到 `[Image #1]` 后继续输入问题，按 Enter 发送。可多次粘贴，或在新行输入另一个 `/image` 命令。
在占位符后按退格键移除附件。Ctrl+R 可重试上次完整请求。图文消息不进入上下键文字历史。

有效上下文里有图片时，主对话自动使用 `deepseek-flash`，包括后续追问。
清空图片上下文后恢复配置的主模型。标题和画像只使用文字预览。
本地图片或截图编码后的 PNG 每张限 11 MiB，图文草稿限 15 MiB（含 Base64），以预留 JSONL 记录空间。
图片和链接会明文保存在本地会话文件中，远程链接由服务端读取。

### 直接在终端跑命令

在聊天框里以 `!` 开头输入本地命令。Loomis 按策略检查并请求必要的确认。如果 Agent 正在运行，命令会排队等这一轮结束。

```
!cargo build
!git log --oneline -5
!ls src/
```

执行结果会显示在对话中。命令本身不会发起模型请求。下一次提问时，Loomis 会把命令、执行状态和输出作为用户上下文一起发给模型，并写入会话历史。请注意输出中可能包含敏感信息。在此之前，`/save` 不会保存待发送的结果，清空上下文、切换会话或退出会丢弃它们。

### 斜杠命令

| 命令 | 作用 |
|------|------|
| `/help` | 显示帮助 |
| `/new` | 开始新对话（清空记忆） |
| `/plan` | 切换 Plan Mode（只读研究 & 规划） |
| `/approve` | 批准计划并退出 Plan Mode |
| `/save [标题]` | 等待写入确认，可同时更新标题 |
| `/rename <标题>` | 只修改会话标题 |
| `/clear` | 清空当前上下文，保留会话 ID 和执行历史 |
| `/resume [UUID]` | 恢复历史对话（弹窗选择） |
| `/threads` | 列出所有已保存的对话 |
| `/stats` | 查看对话统计 |
| `/tools` | 列出可用工具 |
| `/exit` | 退出 |

### 对话持久化

每个会话使用一个 `.loomis/threads/<UUID>.jsonl` 文件。运行中自动追加已确认的消息、工具结果和上下文编辑。压缩只影响模型看到的内容，原始记录仍可回放。退出时等待在途工具和写入完成。

用 `loomis --resume <UUID>` 直接恢复会话，启动时不会额外创建空会话。运行中可用 `/resume` 选择，或输入 `/resume <UUID>`。标题可以重名。


会话文件包含明文消息和工具结果，请保护工作区。硬中断可能没有终态。若工具执行意图已写入但没有结果，先人工核对实际副作用，Loomis 不会自动重做。

### 安全审批

当 Loomis 想执行不在白名单里的命令时，会弹窗问你。用 `↑↓` 选择选项，`Enter` 确认：

```
┌─ 需要你的确认 ───────────────────────────────┐
│  Shell 命令: pip install requests             │
│                                               │
│  ● Approve                                    │
│  ○ Deny                                       │
│  ○ Other: pip install --user requests         │
└───────────────────────────────────────────────┘
```

你可以在 `.loomis/config.toml` 里调整安全策略——哪些命令自动放行、哪些永远拒绝。

### 全链路追踪（Observability）

Loomis 内置了全链路可观测性系统，能够追踪 Agent 内部的所有状态变化：

- **状态栏实时指标** — 底部状态栏显示当前运行的步数、模型逻辑调用、实际重试、工具执行与拒绝次数。Token 总量包含辅助调用和子任务，`+?` 表示部分响应缺少用量。切换会话会重置显示。
- **自动日志记录** — 所有 trace 事件自动写入 `.loomis/logs/loomis.log`（按天滚动），无需手动导出

追踪覆盖的生命周期包括：Agent 运行启停、每个 ReAct 循环步、每次 LLM API 调用（含重试）、每次工具执行、子 Agent 委派等。所有时间数据精确到毫秒级。

### Plan Mode（规划模式）

Plan Mode 让你在动手改代码之前，先让 Loomis 做**只读研究**并写出计划，等你批准后再执行。

**如何工作：**

1. 输入 `/plan` 进入规划模式 — 底部状态栏会显示 `PLAN`
2. Loomis 只能读文件、搜索代码、做调查 — **不能改任何代码**
3. Loomis 会把计划写到 `.loomis/plan.md`（这是它唯一能写的文件）
4. 你查看计划后，输入 `/approve`（或再次 `/plan`）退出规划模式
5. 计划会自动归档到 `.loomis/plan/<摘要>.md`，过去的计划不会丢失
6. Loomis 恢复完整权限，按计划执行

**被限制的工具：** `edit`、`shell`、`write`（除 plan file 外全部拒绝）

**可用的工具：** `read`、`glob`、`grep`、`ls`、`calculator`、`todo`、`ask_user_question`、`task`（子 Agent，已是只读）

适合复杂的、多步骤的任务——先让 Loomis 研究代码库、设计方案，你审查通过后再让它动手。

---

## 配置

Loomis 的所有行为都可通过 `.loomis/config.toml` 配置。首次运行会自动创建，使用安全的默认值。

```toml
# 示例：让 pip 自动执行，不用每次弹窗
[shell.auto_approve]
prefixes = ["cargo", "git", "python", "pip", "npm", "ls", "cat"]

# 永远拒绝的危险命令（正则表达式）
[shell.deny_patterns]
patterns = ["rm\\s+-rf\\s+(/|~)", "sudo\\s+", "shutdown", "reboot"]

# 文件操作限制
[filesystem]
max_read_bytes = 1_048_576   # 单次读取上限 1 MiB
max_write_bytes = 524_288    # 单次写入上限 512 KiB

# 操作配额
[quotas]
max_steps_per_session = 50   # 单次对话最多 50 轮
max_concurrent_shells = 2    # 最多同时跑 2 个命令
```

完整配置项请参考 [SandboxConfig](extensions/sandbox/src/config.rs)。

---

## 测试

```bash
cargo test --all           # 运行所有测试
cargo clippy --all         # 代码检查
```

---

## 许可证

MIT © 2026
