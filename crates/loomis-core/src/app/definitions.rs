//! Seed and scan Markdown definitions on the blocking pool. Keep diagnostics
//! separate from prompts, and resolve child tools against the parent set once.

use super::defaults::{seed_default_skills, seed_default_subagents};
use agent_oxide::{
    skills::SkillRegistry,
    subagent::{SubagentDef, SubagentRegistry},
    tools::ToolRegistry,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Discovery results shared by prompt assembly, plan policy and tool wiring.
pub(super) struct Definitions {
    /// Workspace and user skills in discovery precedence order.
    pub(super) skills: Arc<SkillRegistry>,
    /// Named agents used by the prompt and plan policy.
    pub(super) subagents: SubagentRegistry,
    /// Display-only messages emitted after opening the initial session.
    pub(super) diagnostics: Vec<String>,
}

/// Search workspace definitions before the user's defaults. Bad definitions
/// are reported by the registry and do not prevent the remaining tools loading.
pub(super) fn discover(workspace_root: &Path) -> Definitions {
    let project = workspace_root.join(".loomis");
    let user = user_home().join(".loomis");
    let roots = |category: &str| [project.join(category), user.join(category)];
    seed_default_skills(workspace_root);
    let skills = SkillRegistry::discover_with_diagnostics(&roots("skills"));
    seed_default_subagents(workspace_root);
    let subagents = SubagentRegistry::discover_with_diagnostics(&roots("subagents"));
    let diagnostics = skills
        .diagnostics
        .into_iter()
        .map(|issue| format!("Skill {issue}"))
        .chain(
            subagents
                .diagnostics
                .into_iter()
                .map(|issue| format!("Subagent {issue}")),
        )
        .collect();
    Definitions {
        skills: Arc::new(skills.registry),
        subagents: subagents.registry,
        diagnostics,
    }
}

/// Select once for both the seed prompt and the live registry. Built-in
/// tools win name collisions. No child can grant access to another child.
pub(super) fn select_children(
    parent: &ToolRegistry,
    definitions: &SubagentRegistry,
) -> Vec<SubagentDef> {
    definitions.list().iter().filter_map(|definition| {
        if parent.has(&definition.name) {
            tracing::warn!(name = %definition.name, "Subagent name conflicts with a parent tool");
            return None;
        }
        let mut child = definition.clone();
        child.tools.retain(|name| parent.has(name));
        Some(child)
    }).collect()
}

/// Preserve the local fallback when no home directory is configured.
fn user_home() -> PathBuf {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(key).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::CalculatorTool;

    /// Simulate a shadowed built-in and a child asking for a sibling by name.
    #[test]
    fn children_only_receive_existing_parent_tools() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        for name in ["calculator", "alpha", "beta"] {
            let source = format!(
                "---\nname: {name}\ndescription: >-\n  Test child\ntools: [calculator, alpha, missing]\n---\nInspect input."
            );
            std::fs::write(root.path().join(format!("{name}.md")), source)?;
        }
        let definitions = SubagentRegistry::discover(&[root.path().to_owned()]);
        assert_eq!(definitions.list().len(), 3);
        let mut parent = ToolRegistry::new();
        parent.register(Arc::new(CalculatorTool));
        let children = select_children(&parent, &definitions);
        assert_eq!(
            children
                .iter()
                .map(|child| child.name.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "beta"]
        );
        for child in children {
            assert_eq!(child.tools, ["calculator"]);
        }
        Ok(())
    }
}
