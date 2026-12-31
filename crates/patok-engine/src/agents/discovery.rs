//! The discovery agent: the session that scans the project for worthwhile
//! follow-up work after a build session and appends it to the project's
//! task list. Its result is validated by the file-based discovery-append
//! check engine-side, so its own gate is trivial acceptance.

use patok_core::event::{AgentEvent, AgentRole};
use patok_providers::{DISCOVERY_TOOLS, PLAN_TOOLS, Tool};

use super::{Agent, SPEC_FILE, proposals_block};
use crate::TASK_FILE;

/// Appended to the CLI's own system prompt for discovery sessions.
const DISCOVERY_SYSTEM: &str = "You are the Discovery agent in an autonomous build loop. \
After a build session you scan the project for worthwhile follow-up work and append it to the project's task list. \
You may read, edit and write files; you have no shell. \
Never modify, reorder, check off or delete existing tasks or any other existing text: only append new lines at the end of the task list.";

/// Appended to the CLI's own system prompt for discovery proposer sessions.
const DISCOVERY_PROPOSER_SYSTEM: &str = "You are one of several Discovery proposing agents in an autonomous build loop. \
Your role is to scan the project for worthwhile follow-up work and return your proposals. \
You may only read files; you have no shell and cannot edit or write any file, including TASKS.md. \
Do not edit or write any file. Return your proposed task lines as your final message. \
An orchestrator will review all proposals and decide what gets appended.";

/// The shared investigation steps for discovery prompts.
fn discovery_investigation() -> String {
    format!(
        "1. If {SPEC_FILE} exists in the project root, read it for context.\n\
         2. Read the last 20 lines of {TASK_FILE} to see the most recent tasks, so you do not repeat them.\n\
         3. Scan the project for follow-up work that is genuinely worth doing: bugs, missing pieces and rough edges left by the build work, not padding or nice-to-haves.",
    )
}

/// The shared task-line format rules for discovery. `next` is the first
/// group number the engine computed for this round, one past the highest
/// `T`, `R` or `D` group in the task list, so the agent no longer works the
/// number out from the file itself.
fn discovery_format_rules(next: usize) -> String {
    format!(
        "- Prefer one or a few substantial tasks. Each task should deliver working software that a builder can implement and verify in one session, not scaffolding, stubs or documentation.\n\
         - Do not modify existing tasks, their text, their order or their checkbox state.\n\
         - Each task is a single line in exactly this format: `- [ ] D<N>.1: <description>`. Group numbers are shared by all tasks (T, R and D), so for your first task <N> is {next}, and it goes up by one for each further task (for example `- [ ] D{next}.1: Add ...`). Always use the `.1` suffix and the `D` prefix, never a `T` or `H` prefix.\n\
         - Write the description as plain text on one line: no markdown, no backticks, no bold or italics, no links, no nested lists and no line breaks inside a task line.\n\
         - Make the description specific enough to implement without further questions: what to build, where it plugs in, and how to tell it works.\n\
         - If you find nothing worth doing, add no task."
    )
}

fn discovery_solo(next: usize) -> String {
    format!(
        "Scan the project for worthwhile follow-up work and append one or a few tasks to {TASK_FILE}.\n\n\
         Steps:\n\
         {}\n\
         4. Append the new task lines at the end of {TASK_FILE}. Do not change anything above them.\n\n\
         Guidelines:\n\n{}\n\n\
         Finish with a one-line summary of the tasks you added.",
        discovery_investigation(),
        discovery_format_rules(next),
    )
}

fn discovery_proposer(next: usize) -> String {
    format!(
        "Scan the project for worthwhile follow-up work and return your proposed task lines.\n\n\
         Steps:\n\
         {}\n\
         4. Return the proposed task lines that you would append. Do not actually append them.\n\n\
         Guidelines:\n\n{}\n\n\
         Return your proposed task lines as your final message, or a statement that there are none.",
        discovery_investigation(),
        discovery_format_rules(next),
    )
}

/// The discovery agent's mode: Solo, Proposer or Orchestrator.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DiscoveryMode {
    /// Solo mode - one session that appends the tasks itself.
    Solo,
    /// Proposer mode - read-only, returns proposals as final message.
    Proposer,
    /// Orchestrator mode - receives proposals from multiple agents and makes final decision.
    Orchestrator(String), // proposals block
}

/// One discovery round's agent. `next` is the first group number the engine
/// computed for the round, written into the prompt's format rules.
pub(crate) struct DiscoveryAgent {
    mode: DiscoveryMode,
    next: usize,
}

impl DiscoveryAgent {
    pub(crate) fn new(next: usize) -> Self {
        Self {
            mode: DiscoveryMode::Solo,
            next,
        }
    }

    /// Creates a discovery agent in proposer mode.
    pub(crate) fn proposing(next: usize) -> Self {
        Self {
            mode: DiscoveryMode::Proposer,
            next,
        }
    }

    /// Creates a discovery agent in orchestrator mode with the given proposals.
    pub(crate) fn orchestrating(proposals: &[(u32, String)], next: usize) -> Self {
        Self {
            mode: DiscoveryMode::Orchestrator(proposals_block(proposals)),
            next,
        }
    }
}

impl Agent for DiscoveryAgent {
    type Session = ();

    fn role(&self) -> AgentRole {
        AgentRole::Discovery
    }

    fn system_prompt(&self) -> &'static str {
        match self.mode {
            DiscoveryMode::Solo => DISCOVERY_SYSTEM,
            DiscoveryMode::Proposer => DISCOVERY_PROPOSER_SYSTEM,
            DiscoveryMode::Orchestrator(_) => DISCOVERY_SYSTEM,
        }
    }

    fn user_prompt(&self) -> String {
        match &self.mode {
            DiscoveryMode::Solo => discovery_solo(self.next),
            DiscoveryMode::Proposer => discovery_proposer(self.next),
            DiscoveryMode::Orchestrator(proposals) => {
                format!("{}\n\n{}", discovery_solo(self.next), proposals)
            }
        }
    }

    fn label(&self) -> String {
        "discovery".into()
    }

    fn tools(&self) -> &'static [Tool] {
        match self.mode {
            DiscoveryMode::Proposer => PLAN_TOOLS,
            DiscoveryMode::Solo | DiscoveryMode::Orchestrator(_) => DISCOVERY_TOOLS,
        }
    }

    fn read_only(&self) -> bool {
        matches!(self.mode, DiscoveryMode::Proposer)
    }

    fn validate(&self, _events: &[AgentEvent]) -> Result<Self::Session, String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_prompt_carries_format_rules() {
        let p = discovery_solo(5);
        assert!(p.contains(TASK_FILE) && p.contains(SPEC_FILE));
        assert!(p.contains("<N> is 5"));
        assert!(p.contains("- [ ] D5.1:"));
        assert!(p.contains("- [ ] D<N>.1: <description>"));
        assert!(p.contains("Do not modify existing tasks"));
    }

    /// The sessions that write the task file (solo and orchestrator) get the
    /// writing tool set, are not read-only, and their system prompt no longer
    /// forbids writing.
    #[test]
    fn solo_and_orchestrator_sessions_may_write_the_task_file() {
        for agent in [
            DiscoveryAgent::new(5),
            DiscoveryAgent::orchestrating(&[(1, "x".to_string())], 5),
        ] {
            let tools = agent.tools();
            assert!(tools.contains(&Tool::Edit), "{tools:?}");
            assert!(tools.contains(&Tool::Write), "{tools:?}");
            assert!(!tools.contains(&Tool::Bash), "{tools:?}");
            assert!(!tools.contains(&Tool::WebFetch), "{tools:?}");
            assert!(!tools.contains(&Tool::WebSearch), "{tools:?}");
            assert!(!agent.read_only());

            let system = agent.system_prompt();
            assert!(!system.contains("cannot edit or write"), "{system}");
            assert!(!system.contains("only read"), "{system}");
            assert!(system.contains("read, edit and write"), "{system}");
            assert!(system.contains("no shell"), "{system}");
            assert!(
                system.contains("only append new lines at the end of the task list"),
                "{system}"
            );
        }
    }

    /// Proposer mode stays strictly read-only: the read-only tool set, the
    /// read-only flag and the unchanged prompt.
    #[test]
    fn proposer_sessions_stay_read_only() {
        let agent = DiscoveryAgent::proposing(5);
        assert_eq!(agent.tools(), PLAN_TOOLS);
        assert!(agent.read_only());
        assert!(
            agent
                .system_prompt()
                .contains("cannot edit or write any file"),
            "{}",
            agent.system_prompt()
        );
    }
}
