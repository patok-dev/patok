//! The `Provider` trait and one implementation per back-end.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use patok_core::event::AgentEvent;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

mod catalog;
pub mod claude;
mod cli;
pub mod codex;
mod kind;
#[cfg(any(test, feature = "test-support"))]
pub mod mock;
pub mod models;
mod process;
#[cfg(test)]
pub(crate) mod test_util;
pub mod vibe;

pub use catalog::{CATALOG, ProviderInfo};
pub use kind::{
    INTERACTIVE_TERMINAL_ENV, InteractiveLaunch, ProviderKind, ProviderName,
    strip_from_interactive_env,
};
pub use models::{DiscoveredModel, MODEL_CACHE_TTL, ModelCache};

/// Everything a provider needs to run one agent session.
pub struct SessionRequest {
    /// Model name; `None` lets the CLI pick its default.
    pub model: Option<String>,
    pub prompt: String,
    /// Appended to the CLI's own system prompt, not replacing it.
    pub system_prompt: Option<String>,
    /// Working directory of the agent.
    pub project_dir: PathBuf,
    /// Normalised events are pushed here as the session streams.
    pub events: UnboundedSender<AgentEvent>,
    /// Full path for the raw transcript JSONL file; the parent directory is created if missing.
    pub raw_log_path: PathBuf,
    /// Kill the agent after this long without progress; the hard limit is four times this.
    pub idle_timeout: Duration,
    pub cancel: CancellationToken,
    /// The tools the session may use, provider-neutral; the provider maps each
    /// to its own CLI's tool name(s).
    pub allowed_tools: Vec<Tool>,
    /// Whether the session must not change anything. Separate from the
    /// allowlist, and each provider applies it in its own way: Claude denies
    /// the writing tools, Codex runs its read-only sandbox, and Vibe ignores
    /// it and enforces only the allowlist.
    pub read_only: bool,
}

/// One tool an agent role's allowlist may name, provider-neutral: each provider
/// maps it to its own CLI's tool name(s).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Bash,
    Edit,
    Write,
    Read,
    Glob,
    Grep,
    NotebookEdit,
    WebFetch,
    WebSearch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum ExitKind {
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

/// Outcome of a session. Process-level failures after a successful spawn are reported here,
/// not as errors.
#[derive(Clone, Debug)]
pub struct SessionResult {
    pub success: bool,
    pub exit: ExitKind,
    pub failure: Option<String>,
    pub log_path: Option<PathBuf>,
    /// The provider and model actually used.
    pub provider: String,
    pub model: String,
    /// The provider's stream reported a rate limit during the session.
    pub rate_limited: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("the `{cli}` CLI was not found on PATH; install it or change the provider setting")]
    CliNotFound { cli: String },
    #[error("failed to start `{cli}`: {source}")]
    Spawn { cli: String, source: std::io::Error },
    #[error("cannot write the session transcript at {}: {source}", path.display())]
    Log {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("`{provider}` does not support model discovery")]
    DiscoveryUnsupported { provider: String },
    /// Discovery ran but produced no usable model list. `reason` never quotes harness output
    /// beyond an error message the harness itself reports.
    #[error("model discovery for `{provider}` failed: {reason}")]
    Discovery { provider: String, reason: String },
}

/// One back-end. A provider runs agent sessions, exposes the surface the engine
/// needs to route and start them (whether its CLI is installed, whether it
/// accepts a model choice) and can optionally discover its available models.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Short provider identifier, e.g. `claude`.
    fn slug(&self) -> &'static str;

    /// Whether the harness accepts a model choice, i.e. whether the engine passes
    /// a role's configured model to sessions on this provider. Claude (`--model`),
    /// Codex (`-m`) and Vibe (`--model`) do.
    fn supports_model_selection(&self) -> bool;

    /// The availability check: `Err(CliNotFound)` when the CLI is not on PATH.
    fn check_available(&self) -> Result<(), ProviderError>;

    async fn run_session(&self, request: SessionRequest) -> Result<SessionResult, ProviderError>;

    /// The models the harness reports as available. The default reports
    /// `Err(DiscoveryUnsupported)`; providers that can ask their harness override it.
    async fn discover_models(&self) -> Result<Vec<DiscoveredModel>, ProviderError> {
        Err(ProviderError::DiscoveryUnsupported {
            provider: self.slug().into(),
        })
    }

    /// The harness's trimmed `--version` output, which keys the model cache. The default
    /// reports `Err(DiscoveryUnsupported)`, like `discover_models`.
    async fn harness_version(&self) -> Result<String, ProviderError> {
        Err(ProviderError::DiscoveryUnsupported {
            provider: self.slug().into(),
        })
    }
}

/// The provider for `kind`, after checking that its CLI is on `PATH`.
pub fn resolve(kind: ProviderKind) -> Result<std::sync::Arc<dyn Provider>, ProviderError> {
    let provider: std::sync::Arc<dyn Provider> = match kind {
        ProviderKind::Claude => std::sync::Arc::new(claude::Claude),
        ProviderKind::Vibe => std::sync::Arc::new(vibe::Vibe),
        ProviderKind::Codex => std::sync::Arc::new(codex::Codex),
    };
    provider.check_available()?;
    Ok(provider)
}

/// The Builder role's tool allowlist.
pub const BUILDER_TOOLS: &[Tool] = &[
    Tool::Bash,
    Tool::Edit,
    Tool::Write,
    Tool::Read,
    Tool::Glob,
    Tool::Grep,
    Tool::NotebookEdit,
    Tool::WebFetch,
    Tool::WebSearch,
];

/// The Planner role's tool allowlist: read-only exploration plus file writes, no shell or web.
pub const PLANNER_TOOLS: &[Tool] = &[Tool::Read, Tool::Glob, Tool::Grep, Tool::Edit, Tool::Write];

/// The Discovery role's tool allowlist for the sessions that write the task
/// file (solo and orchestrator): read, search, edit and write, no shell or
/// web. Discovery proposers stay read-only on [`PLAN_TOOLS`].
pub use PLANNER_TOOLS as DISCOVERY_TOOLS;

/// The Reviewer role's tool allowlist: read-only exploration -- Read, Glob, Grep only.
/// Reviewers no longer run shell commands, edit or write files; the engine turns
/// qualifying findings into R tasks instead (SPEC section 5).
pub const REVIEWER_TOOLS: &[Tool] = &[Tool::Read, Tool::Glob, Tool::Grep];

/// The Plan role's tool allowlist: read-only exploration, no edits, writes, shell or web.
pub const PLAN_TOOLS: &[Tool] = &[Tool::Read, Tool::Glob, Tool::Grep];

/// The Research role's tool allowlist: read and search
/// the project, run shell commands and look things up on the web.
pub const RESEARCH_TOOLS: &[Tool] = &[
    Tool::Read,
    Tool::Glob,
    Tool::Grep,
    Tool::Bash,
    Tool::Write,
    Tool::WebFetch,
    Tool::WebSearch,
];

pub use patok_core::utils::executable::cli_in;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reviewer_allowlist_is_the_spec_reviewer_row() {
        // Reviewers are read-only: Read, Glob, Grep only (SPEC section 5).
        assert_eq!(REVIEWER_TOOLS, &[Tool::Read, Tool::Glob, Tool::Grep]);
    }

    /// Every catalog provider accepts a model choice; the default mock does not.
    #[test]
    fn all_catalog_providers_support_model_selection() {
        assert!(claude::Claude.supports_model_selection());
        assert!(codex::Codex.supports_model_selection());
        assert!(vibe::Vibe.supports_model_selection());
        assert!(!mock::MockProvider::new(vec![]).supports_model_selection());
        assert!(
            mock::MockProvider::new(vec![])
                .with_model_selection(true)
                .supports_model_selection()
        );
    }

    /// A provider that overrides neither discovery method keeps the trait
    /// defaults, which report `DiscoveryUnsupported`.
    struct NoDiscovery;

    #[async_trait]
    impl Provider for NoDiscovery {
        fn slug(&self) -> &'static str {
            "nodiscovery"
        }

        fn supports_model_selection(&self) -> bool {
            false
        }

        fn check_available(&self) -> Result<(), ProviderError> {
            Ok(())
        }

        async fn run_session(
            &self,
            _request: SessionRequest,
        ) -> Result<SessionResult, ProviderError> {
            unreachable!("no session runs in this test")
        }
    }

    #[tokio::test]
    async fn discovery_is_unsupported_by_default() {
        match NoDiscovery.discover_models().await {
            Err(ProviderError::DiscoveryUnsupported { provider }) => {
                assert_eq!(provider, "nodiscovery")
            }
            other => panic!("unexpected result: {other:?}"),
        }
        match NoDiscovery.harness_version().await {
            Err(ProviderError::DiscoveryUnsupported { provider }) => {
                assert_eq!(provider, "nodiscovery")
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    /// Whichever side of the availability check this machine lands on, the error or the
    /// provider must name codex.
    #[test]
    fn resolve_codex_names_the_codex_cli() {
        match resolve(ProviderKind::Codex) {
            Ok(provider) => assert_eq!(provider.slug(), "codex"),
            Err(ProviderError::CliNotFound { cli }) => assert_eq!(cli, "codex"),
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
}
