//! Build the complete set of parent tools before resolving child permissions.
//! The returned registry has no session dependency and contains no child tools.

use super::{PlanModeState, TodoItem};
use crate::tools::{
    AskUserQuestionTool, CalculatorTool, EditTool, EnterPlanModeTool, ExitPlanModeTool, GlobTool,
    GrepTool, LsTool, ReadTool, ShellTool, SkillTool, TodoTool, WriteTool,
};
use agent_oxide::{
    sandbox::SandboxConfig,
    skills::{ActiveSkills, SkillRegistry},
    tools::ToolRegistry,
};
use std::{
    path::Path,
    sync::{Arc, RwLock},
};

/// Share tool state with the driver and hooks. Use the same validated
/// workspace for all file operations.
pub(super) fn parent_tools(
    workspace: Arc<agent_oxide::sandbox::WorkspaceFs>,
    workspace_root: &Path,
    sandbox_config: &SandboxConfig,
    plan_mode: Arc<PlanModeState>,
    todo_state: Arc<RwLock<Vec<TodoItem>>>,
    skill_registry: Arc<SkillRegistry>,
    active_skills: ActiveSkills,
) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(CalculatorTool));
    registry.register(Arc::new(ReadTool::new(workspace.clone())));
    registry.register(Arc::new(EditTool::new(workspace.clone())));
    registry.register(Arc::new(WriteTool::new(workspace.clone())));
    registry.register(Arc::new(GlobTool::new(workspace.clone())));
    registry.register(Arc::new(GrepTool::new(workspace.clone())));
    registry.register(Arc::new(LsTool::new(workspace)));
    registry.register(Arc::new(ShellTool::new(
        workspace_root.to_path_buf(),
        sandbox_config,
    )));
    registry.register(Arc::new(AskUserQuestionTool));
    registry.register(Arc::new(TodoTool::new(todo_state)));
    let directory = workspace_root.join(".loomis");
    let plan = directory.join("plan.md");
    registry.register(Arc::new(EnterPlanModeTool::new(
        plan_mode.clone(),
        plan.clone(),
    )));
    registry.register(Arc::new(ExitPlanModeTool::new(
        plan_mode,
        plan,
        directory.join("plan"),
    )));
    registry.register(Arc::new(SkillTool::new(skill_registry, active_skills)));
    registry
}
