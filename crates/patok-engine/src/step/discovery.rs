//! The discovery step.

use patok_core::event::{AgentRole, AgentSlot, NoticeLevel};

use crate::agents::{Agent, DiscoveryAgent};
use crate::context::SessionContext;
use crate::step::agent_run::{AgentPrompt, StageExit, StageStart, StageWords, run_stage};
use crate::step::fanout::{ProposalConfig, Proposals, announce_members, run_proposals};
use crate::task_list::file::next_task_number;

/// The discovery step (T180.4, section 9 of docs/private/engine-restructure.md):
/// one discovery session that appends follow-up tasks. The shell is told the
/// discovery agent is the active agent for the whole round (T11.1). The exit
/// is returned: the caller runs the post-run append validation
/// ([`ValidateAppendStep`](crate::step::validate_append::ValidateAppendStep))
/// on every exit, completed or not.
pub(crate) struct DiscoveryStep<'a> {
    ctx: &'a SessionContext,
}

impl<'a> DiscoveryStep<'a> {
    pub(crate) fn new(ctx: &'a SessionContext) -> Self {
        Self { ctx }
    }

    /// One discovery session: the round announces itself, so there is no
    /// earlier announcement to pass. `before` is the task file content
    /// before the discovery round. Returns the agent exit.
    pub(crate) async fn run(&self, before: &str) -> StageExit {
        // Check if we have multiple discovery agents configured
        let members = self.ctx.members(AgentRole::Discovery);

        if let Some(members) = members.as_deref() {
            if members.len() >= 2 {
                // Multi-agent discovery with proposers and orchestrator
                self.run_multi_agent(before, members).await
            } else {
                // Only one member, run as single agent (original path)
                self.run_single_agent(before).await
            }
        } else {
            // No extra agents configured, run as single agent (original path)
            self.run_single_agent(before).await
        }
    }

    async fn run_single_agent(&self, before: &str) -> StageExit {
        let agent = DiscoveryAgent::new(next_task_number(before));
        let (provider, model) = self.ctx.for_role(agent.role());
        let (exit, record) = run_stage(
            self.ctx,
            &provider,
            model.as_deref(),
            StageStart::Announce,
            agent.role(),
            AgentPrompt::of(&agent),
            StageWords {
                capture: false,
                could_not_start: "discovery could not start".into(),
                default_failure: "discovery failed".into(),
                cancelled_notice: Some("Discovery cancelled.".into()),
                failure_level: NoticeLevel::Error,
                failure_prefix: "discovery: ".into(),
                failure_suffix: String::new(),
            },
        )
        .await;
        record.write(&serde_json::Value::Null);
        exit
    }

    async fn run_multi_agent(&self, before: &str, members: &[crate::context::Member]) -> StageExit {
        // Build the proposer agent first so its prompt can be announced (T12.1).
        let base_agent = DiscoveryAgent::proposing(next_task_number(before));

        // Announce all members with the prompt they will each be sent.
        let start_instants = announce_members(
            self.ctx,
            AgentRole::Discovery,
            members,
            &base_agent.user_prompt(),
        )
        .await;

        // Run all members as proposers
        let config = ProposalConfig::discovery();

        let proposals = run_proposals(
            self.ctx,
            AgentRole::Discovery,
            members,
            &start_instants,
            before,
            &base_agent,
            config,
        )
        .await;

        match proposals {
            Proposals::Cancelled => StageExit::Cancelled,
            Proposals::AllFailed => StageExit::Failed,
            Proposals::Ready(proposals_list) => {
                // Run the orchestrator with member 1 (index 0). The file is
                // re-read because a task injected while the proposers run
                // would otherwise take the same number the prompt writes;
                // the re-read only narrows that window -- an inject that
                // still lands during the session collides with the prompt's
                // number and is renumbered after the round in
                // `check_appended` (R28.2). ctx.read_before() is not used
                // here because it resets the append baseline.
                let orch_member = &members[0];
                let current = std::fs::read_to_string(self.ctx.task_file())
                    .unwrap_or_else(|_| before.to_string());
                let orch_agent =
                    DiscoveryAgent::orchestrating(&proposals_list, next_task_number(&current));

                let mut prompt = AgentPrompt::of(&orch_agent);
                prompt.slot = Some(AgentSlot::Orchestrator);

                let (exit, record) = run_stage(
                    self.ctx,
                    &orch_member.provider,
                    orch_member.model.as_deref(),
                    StageStart::Announce,
                    orch_agent.role(),
                    prompt,
                    StageWords {
                        capture: false,
                        could_not_start: "discovery orchestrator could not start".into(),
                        default_failure: "discovery orchestrator failed".into(),
                        cancelled_notice: Some("Discovery cancelled.".into()),
                        failure_level: NoticeLevel::Error,
                        failure_prefix: "discovery orchestrator: ".into(),
                        failure_suffix: String::new(),
                    },
                )
                .await;
                record.write(&serde_json::Value::Null);
                exit
            }
        }
    }
}
