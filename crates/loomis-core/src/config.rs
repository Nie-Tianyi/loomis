//! Core configuration — the single entry for frontends to configure the
//! agent runtime.

use std::path::PathBuf;

use agent_oxide::sandbox::SandboxConfig;

/// Default main agent model.
pub const DEFAULT_MODEL: &str = "deepseek-v4-pro";
/// Default cheap model (compaction, profile synthesis, subagents).
pub const DEFAULT_FLASH_MODEL: &str = "deepseek-v4-flash";

/// Apply the Loomis audit destination without granting extra filesystem access.
/// Invalid policies fall back to these settings without changing the file.
fn sandbox_defaults() -> SandboxConfig {
    let mut config = SandboxConfig::default();
    config.audit.log_file = ".loomis/audit.jsonl".into();
    config
}

/// Seed new workspace configurations with the local Rust dependency cache.
/// Existing policies, including empty read-only lists, take precedence.
fn initial_sandbox() -> SandboxConfig {
    let mut config = sandbox_defaults();
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|home| PathBuf::from(home).join(".cargo"))
        });
    if let Some(registry) = cargo_home.map(|home| home.join("registry"))
        && registry.is_absolute()
        && registry.is_dir()
        && let Some(path) = registry.to_str()
    {
        config.filesystem.read_only_paths.push(path.to_owned());
    }
    config
}

/// Everything [`Runtime::build`](crate::Runtime::build) needs to assemble
/// the agent. Builder-style: `CoreConfig::new(api_key, workspace_root)
/// .model(..).flash_model(..)`.
pub struct CoreConfig {
    pub api_key: String,
    pub workspace_root: PathBuf,
    pub model: String,
    pub flash_model: String,
    /// Generate a title from the first confirmed prompt using one extra Flash call.
    pub auto_title: bool,
    /// Explicit sandbox policy. `None` → load `<ws>/.loomis/config.toml`
    /// with safe defaults if the file is missing.
    pub sandbox: Option<SandboxConfig>,
    /// Session directory relative to the workspace, or an absolute path.
    pub sessions_dir: PathBuf,
    /// Open this existing session before constructing the agent.
    pub resume: Option<String>,
    /// Local fixture endpoint. Never change process-wide provider settings.
    #[cfg(test)]
    pub(crate) test_endpoint: Option<String>,
}

impl CoreConfig {
    pub fn new(api_key: impl Into<String>, workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            api_key: api_key.into(),
            workspace_root: workspace_root.into(),
            model: DEFAULT_MODEL.into(),
            flash_model: DEFAULT_FLASH_MODEL.into(),
            auto_title: true,
            sandbox: None,
            sessions_dir: ".loomis/threads".into(),
            resume: None,
            #[cfg(test)]
            test_endpoint: None,
        }
    }

    /// Resume directly on startup without creating a throwaway session.
    pub fn resume(mut self, id: impl Into<String>) -> Self {
        self.resume = Some(id.into());
        self
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn flash_model(mut self, model: impl Into<String>) -> Self {
        self.flash_model = model.into();
        self
    }

    /// Disable automatic titles when the frontend manages its own session names.
    pub fn auto_title(mut self, enabled: bool) -> Self {
        self.auto_title = enabled;
        self
    }

    pub fn sandbox(mut self, config: SandboxConfig) -> Self {
        self.sandbox = Some(config);
        self
    }

    /// Override the directory for UUID-named session files.
    pub fn sessions_dir(mut self, directory: impl Into<PathBuf>) -> Self {
        self.sessions_dir = directory.into();
        self
    }

    /// Prefer an explicit policy, then load the workspace file verbatim.
    /// Missing files receive Loomis defaults. Existing files inherit framework
    /// defaults for omitted fields. Read or parse errors leave the file intact.
    pub(crate) fn resolve_sandbox(&self) -> SandboxConfig {
        if let Some(config) = &self.sandbox {
            return config.clone();
        }

        let config_path = self.workspace_root.join(".loomis").join("config.toml");
        SandboxConfig::load_or_init(&config_path, initial_sandbox).unwrap_or_else(|error| {
            tracing::warn!(
                path = %config_path.display(),
                %error,
                "Failed to load sandbox config, using safe defaults"
            );
            sandbox_defaults()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify the serialized template independently of the runtime resolver.
    #[test]
    fn new_workspace_persists_loomis_audit_path() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let config = CoreConfig::new("test", workspace.path());
        let path = workspace.path().join(".loomis/config.toml");

        assert_eq!(
            config.resolve_sandbox().audit.log_file,
            ".loomis/audit.jsonl"
        );
        assert!(path.is_file());
        assert_eq!(
            SandboxConfig::load(&path)?.audit.log_file,
            ".loomis/audit.jsonl"
        );
        Ok(())
    }

    /// The framework default is also a valid user-selected destination.
    #[test]
    fn existing_policy_preserves_explicit_audit_paths() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let config = CoreConfig::new("test", workspace.path());
        let directory = workspace.path().join(".loomis");
        std::fs::create_dir(&directory)?;
        let path = directory.join("config.toml");

        // Simulate editing the same file between launches.
        for destination in [".agent/audit.jsonl", "custom/audit.jsonl"] {
            let policy = format!("[audit]\nlog_file = '{destination}'\n");
            std::fs::write(&path, &policy)?;
            assert_eq!(config.resolve_sandbox().audit.log_file, destination);
            assert_eq!(std::fs::read_to_string(&path)?, policy);
        }
        Ok(())
    }

    /// User configuration can opt out of the Cargo registry on every launch.
    #[test]
    fn existing_config_keeps_empty_read_only_paths() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let config = CoreConfig::new("test", workspace.path());
        let dir = workspace.path().join(".loomis");
        std::fs::create_dir(&dir)?;
        std::fs::write(
            dir.join("config.toml"),
            "[filesystem]\nread_only_paths = []",
        )?;
        assert!(
            config
                .resolve_sandbox()
                .filesystem
                .read_only_paths
                .is_empty()
        );
        Ok(())
    }
}
