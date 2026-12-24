//! Hook that maintains a `[TODO]` System message in memory.
//!
//! Fires in [`before_llm_call`](agent_oxide::engine::AgentHook::before_llm_call), which runs
//! **after** all tool results have been written to memory.  This avoids the
//! API message-ordering constraint: an assistant message with `tool_calls`
//! must be immediately followed by tool-result messages — a System message
//! injected during tool execution would break that ordering.
//!
//! A nonempty list produces one System block. Clearing the list retires
//! the block. Unchanged lists keep their position and revision.

use std::sync::{Arc, RwLock};

use agent_oxide::engine::AgentHook;

#[cfg(test)]
use agent_oxide::provider::{Message, Role};

use crate::tools::{TODO_MARKER, TodoItem};

// ── TodoListHook ─────────────────────────────────────────────────────────────

/// Maintains the `[TODO]` System message in conversation memory.
///
/// Reads the shared todo-list state on every LLM call and synchronises
/// it to memory.  The hook is stateless — it always derives the System
/// message content from the current state, so it's safe across `/new`,
/// thread resume, and compaction.
pub struct TodoListHook {
    /// Shared todo list — read every `before_llm_call`.
    state: Arc<RwLock<Vec<TodoItem>>>,
}

impl TodoListHook {
    pub fn new(state: Arc<RwLock<Vec<TodoItem>>>) -> Self {
        Self { state }
    }
}

#[agent_oxide::async_trait]
impl AgentHook for TodoListHook {
    /// Synchronise the `[TODO]` System message with the current shared state.
    ///
    /// Called by the agent loop **before** building the context vector for
    /// the next LLM call — all tool results from the previous step are
    /// already committed to memory, so inserting a System message here does
    /// not violate any API ordering constraint.
    async fn before_llm_call(
        &self,
        _session_id: &str,
        mem: &agent_oxide::Memory,
        _ctx: &mut agent_oxide::HookContext<'_>,
    ) -> Result<Option<agent_oxide::memory::ContextPatch>, agent_oxide::AgentError> {
        let state = self
            .state
            .read()
            .map_err(|_| agent_oxide::AgentError::Memory("todo lock poisoned".into()))?;
        let mut contents = Vec::new();
        if !state.is_empty() {
            let json = serde_json::to_string(&*state)
                .map_err(|e| agent_oxide::AgentError::Memory(e.to_string()))?;
            contents.push(format!("{TODO_MARKER} {json}"));
        }
        Ok(mem.system_patch("todo", TODO_MARKER, contents)?)
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::memory::Memory;

    fn make_state(items: Vec<TodoItem>) -> Arc<RwLock<Vec<TodoItem>>> {
        Arc::new(RwLock::new(items))
    }

    fn make_item(seq: u32, status: &str) -> TodoItem {
        TodoItem {
            content: format!("Task {seq}"),
            status: status.to_string(),
            active_form: format!("Doing task {seq}"),
        }
    }

    #[tokio::test]
    async fn test_inserts_todo_system_message_when_list_non_empty() {
        let state = make_state(vec![make_item(1, "pending"), make_item(2, "in_progress")]);
        let mut memory = Memory::new();
        let hook = TodoListHook::new(state);

        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        let todo_msg = mem.messages().iter().find(|m| {
            m.role == Role::System
                && m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(TODO_MARKER)
        });
        assert!(todo_msg.is_some(), "expected [TODO] System message");
        let content = &todo_msg.unwrap().content.text_preview();
        assert!(content.contains("Task 1"));
        assert!(content.contains("Task 2"));
    }

    #[tokio::test]
    async fn test_removes_todo_system_message_when_list_empty() {
        let state = make_state(vec![]);
        let mut memory = Memory::new();

        // Pre-seed memory with a [TODO] message
        {
            let mem = &mut memory;
            mem.push(Message::new(
                Role::System,
                format!("{TODO_MARKER} [{{\"content\":\"old\"}}]"),
            ));
        }

        let hook = TodoListHook::new(state);
        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        let todo_count = mem
            .messages()
            .iter()
            .filter(|m| {
                m.role == Role::System
                    && m.content
                        .as_text()
                        .unwrap_or_default()
                        .starts_with(TODO_MARKER)
            })
            .count();
        assert_eq!(
            todo_count, 0,
            "expected [TODO] message to be removed when list is empty"
        );
    }

    #[tokio::test]
    async fn test_replaces_existing_todo_message() {
        let state = make_state(vec![make_item(1, "completed")]);
        let mut memory = Memory::new();

        // Pre-seed with an old [TODO] message
        {
            let mem = &mut memory;
            mem.push(Message::new(
                Role::System,
                format!("{TODO_MARKER} [{{\"content\":\"old task\"}}]"),
            ));
        }

        let hook = TodoListHook::new(state);
        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        let todo_count = mem
            .messages()
            .iter()
            .filter(|m| {
                m.role == Role::System
                    && m.content
                        .as_text()
                        .unwrap_or_default()
                        .starts_with(TODO_MARKER)
            })
            .count();
        assert_eq!(
            todo_count, 1,
            "should still have exactly one [TODO] message"
        );

        let todo_msg = mem
            .messages()
            .iter()
            .find(|m| {
                m.role == Role::System
                    && m.content
                        .as_text()
                        .unwrap_or_default()
                        .starts_with(TODO_MARKER)
            })
            .unwrap();
        assert!(
            todo_msg.content.text_preview().contains("Task 1"),
            "should contain new content, got: {}",
            todo_msg.content.text_preview()
        );
        assert!(
            !todo_msg.content.text_preview().contains("old task"),
            "should NOT contain old content, got: {}",
            todo_msg.content.text_preview()
        );
    }

    #[tokio::test]
    async fn test_inserts_todo_after_system_block_not_at_front() {
        let state = make_state(vec![make_item(1, "pending")]);
        let mut memory = Memory::new();

        // Seed a static system prompt + one user message, like a real run.
        {
            let mem = &mut memory;
            mem.push(Message::new(Role::System, "You are a helpful assistant."));
            mem.push(Message::new(Role::User, "hello"));
        }

        let hook = TodoListHook::new(state);
        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        let todo_idx = mem
            .messages()
            .iter()
            .position(|m| {
                m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(TODO_MARKER)
            })
            .expect("[TODO] message should exist");
        assert!(
            todo_idx > 0,
            "[TODO] must not sit at the front of the request"
        );
        assert!(
            mem.messages()[..todo_idx]
                .iter()
                .all(|m| m.role == Role::System),
            "messages before [TODO] should all be System (stable cache prefix)"
        );
        let first_user = mem
            .messages()
            .iter()
            .position(|m| m.role == Role::User)
            .expect("seeded user message should exist");
        assert!(
            todo_idx < first_user,
            "[TODO] should sit before the conversation history"
        );
    }

    #[tokio::test]
    async fn test_does_not_affect_other_system_messages() {
        let state = make_state(vec![make_item(1, "pending")]);
        let mut memory = Memory::new();

        // Pre-seed with a non-todo System message
        {
            let mem = &mut memory;
            mem.push(Message::new(Role::System, "Some other system message"));
        }

        let hook = TodoListHook::new(state);
        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        assert!(
            mem.messages()
                .iter()
                .any(|m| m.role == Role::System && m.content == "Some other system message"),
            "non-todo System message should be preserved"
        );
    }

    #[tokio::test]
    async fn test_todo_lands_after_compact_summary() {
        // Regression: TodoListHook is registered AFTER MacroCompactHook so
        // [TODO] lands at the very tail of the System block, after any
        // [COMPACT_SUMMARY].  A plan update then only invalidates the cache
        // prefix past the history boundary, never the compaction summary.
        let state = make_state(vec![make_item(1, "pending")]);
        let mut memory = Memory::new();

        {
            let mem = &mut memory;
            mem.push(Message::new(Role::System, "[SYSPROMPT] static head"));
            mem.push(Message::new(
                Role::System,
                format!(
                    "{} summary text",
                    agent_oxide::compact::COMPACT_SUMMARY_MARKER
                ),
            ));
            mem.push(Message::new(Role::User, "hello"));
        }

        let hook = TodoListHook::new(state);
        crate::hooks::edit(&hook, &mut memory).await;

        let mem = &memory;
        let summary_pos = mem
            .messages()
            .iter()
            .position(|m| {
                m.content
                    .as_text()
                    .unwrap_or_default()
                    .starts_with(agent_oxide::compact::COMPACT_SUMMARY_MARKER)
            })
            .expect("[COMPACT_SUMMARY] message should be preserved");
        let todo_pos = mem
            .messages()
            .iter()
            .position(|m| {
                m.role == Role::System
                    && m.content
                        .as_text()
                        .unwrap_or_default()
                        .starts_with(TODO_MARKER)
            })
            .expect("[TODO] message should exist");
        let user_pos = mem
            .messages()
            .iter()
            .position(|m| m.role == Role::User)
            .expect("user message should exist");

        assert!(
            summary_pos < todo_pos && todo_pos < user_pos,
            "expected [COMPACT_SUMMARY] < [TODO] < user history, got \
             summary={summary_pos} todo={todo_pos} user={user_pos}"
        );
    }
}
