//! Install the embedded skill and investigator before registry discovery.
//! A failed scan leaves the directory untouched. Startup can still discover
//! definitions from other roots when the workspace is read-only.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// Offer the skill generator on first use of this workspace.
pub(super) fn seed_default_skills(workspace_root: &Path) {
    seed(
        workspace_root,
        "skills",
        "skill-generator.md",
        include_str!("../../skills/skill-generator.md"),
    );
}

/// Offer the read-only investigator on first use of this workspace.
pub(super) fn seed_default_subagents(workspace_root: &Path) {
    seed(
        workspace_root,
        "subagents",
        "investigator.md",
        include_str!("../../subagents/investigator.md"),
    );
}

/// Report optional setup failures with the intended file path, never its body.
fn seed(workspace_root: &Path, group: &str, filename: &str, body: &str) {
    let directory = workspace_root.join(".loomis").join(group);
    if let Err(error) = install_if_empty(&directory, filename, body) {
        tracing::warn!(path = %directory.join(filename).display(), %error, "Failed to install default definition");
    }
}

/// Skip directories containing Markdown. Propagate filesystem errors so a
/// failed listing cannot be mistaken for an empty directory.
fn install_if_empty(directory: &Path, filename: &str, body: &str) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    for entry in fs::read_dir(directory)? {
        if entry?
            .path()
            .extension()
            .is_some_and(|extension| extension == "md")
        {
            return Ok(());
        }
    }

    // Another process may create the target after the scan. Never truncate it.
    let path = directory.join(filename);
    let mut file = match fs::File::create_new(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error),
    };
    file.write_all(body.as_bytes())?;
    tracing::info!(path = %path.display(), "Installed default definition");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::{skills::SkillRegistry, subagent::SubagentRegistry};

    /// An existing target may contain local edits even when its name matches the default.
    #[test]
    fn repeated_installation_preserves_local_edits() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("custom.md");
        fs::write(&path, "edited")?;
        install_if_empty(directory.path(), "custom.md", "embedded")?;
        assert_eq!(fs::read_to_string(path)?, "edited");
        Ok(())
    }

    #[test]
    fn test_seeds_when_no_skills_exist() {
        let tmp = tempfile::tempdir().unwrap();
        seed_default_skills(tmp.path());
        let seeded = tmp
            .path()
            .join(".loomis")
            .join("skills")
            .join("skill-generator.md");
        assert!(seeded.exists(), "seed file should be created");
        let content = std::fs::read_to_string(&seeded).unwrap();
        assert!(content.contains("name: skill-generator"));
        assert!(content.contains("YAML frontmatter"));
    }

    #[test]
    fn test_idempotent_when_skills_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let skills_dir = tmp.path().join(".loomis").join("skills");
        std::fs::create_dir_all(&skills_dir).unwrap();
        // Create a user skill.
        std::fs::write(
            skills_dir.join("my-skill.md"),
            "---\nname: my-skill\ndescription: User skill.\n---\nBody.",
        )
        .unwrap();

        seed_default_skills(tmp.path());

        // The default skill should NOT overwrite the user's skill.
        let user_skill = std::fs::read_to_string(skills_dir.join("my-skill.md")).unwrap();
        assert!(user_skill.contains("name: my-skill"));
        // The seed file should not exist because .md files already existed.
        assert!(
            !skills_dir.join("skill-generator.md").exists(),
            "seed file should not be created when skills already exist"
        );
    }

    #[test]
    fn test_idempotent_when_directory_missing() {
        // No .loomis/ directory at all — seed should create it.
        let tmp = tempfile::tempdir().unwrap();
        let looms_dir = tmp.path().join(".loomis");
        assert!(!looms_dir.exists(), "precondition: no .loomis dir");

        seed_default_skills(tmp.path());

        assert!(looms_dir.exists(), ".loomis should be created");
        assert!(
            looms_dir.join("skills").join("skill-generator.md").exists(),
            "seed file should be created"
        );
    }

    #[test]
    fn test_seeded_skill_discovered_by_registry() {
        let tmp = tempfile::tempdir().unwrap();
        seed_default_skills(tmp.path());
        let paths = vec![tmp.path().join(".loomis").join("skills")];
        let reg = SkillRegistry::discover(&paths);
        assert_eq!(reg.list().len(), 1);
        let skill = reg.by_name("skill-generator").unwrap();
        assert_eq!(skill.name, "skill-generator");
        assert!(!skill.content.is_empty());
        assert!(skill.content.contains("YAML frontmatter"));
    }

    #[test]
    fn test_subagent_seeds_when_empty() {
        let tmp = tempfile::tempdir().unwrap();
        seed_default_subagents(tmp.path());
        let seeded = tmp
            .path()
            .join(".loomis")
            .join("subagents")
            .join("investigator.md");
        assert!(seeded.exists(), "seed file should be created");
        let content = std::fs::read_to_string(&seeded).unwrap();
        assert!(content.contains("name: investigator"));
    }

    #[test]
    fn test_subagent_seed_idempotent_when_files_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let subagents_dir = tmp.path().join(".loomis").join("subagents");
        std::fs::create_dir_all(&subagents_dir).unwrap();
        // Create a user definition.
        std::fs::write(
            subagents_dir.join("my-agent.md"),
            "---\nname: my-agent\ndescription: User agent.\ntools: [read]\n---\nBody.",
        )
        .unwrap();

        seed_default_subagents(tmp.path());

        // The user's definition must not be overwritten.
        let user_def = std::fs::read_to_string(subagents_dir.join("my-agent.md")).unwrap();
        assert!(user_def.contains("name: my-agent"));
        // The seed file should not exist because .md files already existed.
        assert!(
            !subagents_dir.join("investigator.md").exists(),
            "seed file should not be created when definitions already exist"
        );
    }

    #[test]
    fn test_subagent_seed_creates_missing_dir() {
        // No .loomis/ directory at all — seed should create it.
        let tmp = tempfile::tempdir().unwrap();
        let looms_dir = tmp.path().join(".loomis");
        assert!(!looms_dir.exists(), "precondition: no .loomis dir");

        seed_default_subagents(tmp.path());

        assert!(looms_dir.exists(), ".loomis should be created");
        assert!(
            looms_dir.join("subagents").join("investigator.md").exists(),
            "seed file should be created"
        );
    }

    #[test]
    fn test_seeded_subagent_discovered_by_registry() {
        let tmp = tempfile::tempdir().unwrap();
        seed_default_subagents(tmp.path());
        let paths = vec![tmp.path().join(".loomis").join("subagents")];
        let reg = SubagentRegistry::discover(&paths);
        assert_eq!(reg.list().len(), 1);
        let def = reg.by_name("investigator").unwrap();
        assert_eq!(def.name, "investigator");
        assert_eq!(def.tools, vec!["read", "ls", "glob", "grep", "calculator"]);
        assert!(!def.system_prompt.is_empty());
    }
}
