//! The queue-creation research step and its report save.

use std::time::Instant;

use patok_core::event::{AgentRole, AgentSlot, NoticeLevel};

use crate::agents::{Agent, ResearchQueueAgent};
use crate::artifact;
use crate::context::SessionContext;
use crate::pipeline::queue_creation::QueueCreation;
use crate::step::agent_run::{AgentPrompt, StageExit, StageStart, StageWords, run_stage};
use crate::step::fanout::{ProposalConfig, Proposals, announce_members, run_proposals};
use crate::step::research::write_research_report;

/// The agent a queue-creation run opens with: the proposing agent when the run
/// fans out, otherwise the solo bootstrap or scan agent. The command and both
/// step paths use this one helper so the announced prompt (T12.1) and the sent
/// prompt cannot drift.
pub(crate) fn opening_agent(kind: QueueCreation, fanout: bool) -> ResearchQueueAgent {
    if fanout {
        ResearchQueueAgent::proposing(kind == QueueCreation::Bootstrap)
    } else {
        match kind {
            QueueCreation::Bootstrap => ResearchQueueAgent::bootstrap(),
            QueueCreation::Scan => ResearchQueueAgent::scan(),
        }
    }
}

/// The queue-creation research step (T180.4, section 9 of
/// docs/private/engine-restructure.md): one research session for the
/// Bootstrap or Scan kind (T69.1). The shell is told the research agent is
/// the active agent for the whole run (T11.1).
pub(crate) struct QueueResearchStep<'a> {
    ctx: &'a SessionContext,
}

impl<'a> QueueResearchStep<'a> {
    pub(crate) fn new(ctx: &'a SessionContext) -> Self {
        Self { ctx }
    }

    /// One research session of `kind`. `start` is the instant the run was
    /// announced in `start_queue_creation` under the state guard (T24.1).
    /// `before` is the task file content before the queue creation.
    /// Returns the report text only when the session completed; `None`
    /// otherwise.
    pub(crate) async fn run(
        &self,
        kind: QueueCreation,
        before: &str,
        start: Instant,
    ) -> Option<String> {
        // Check if we have multiple research agents configured
        let members = self.ctx.members(AgentRole::Research);

        if let Some(members) = members.as_deref() {
            if members.len() >= 2 {
                // Multi-agent queue creation with proposers and orchestrator
                self.run_multi_agent(kind, before, start, members).await
            } else {
                // Only one member, run as single agent (original path)
                self.run_single_agent(kind, start).await
            }
        } else {
            // No extra agents configured, run as single agent (original path)
            self.run_single_agent(kind, start).await
        }
    }

    async fn run_single_agent(&self, kind: QueueCreation, start: Instant) -> Option<String> {
        let agent = opening_agent(kind, false);
        let (provider, model) = self.ctx.for_role(agent.role());
        let (exit, record) = run_stage(
            self.ctx,
            &provider,
            model.as_deref(),
            StageStart::Announced(start),
            agent.role(),
            AgentPrompt::of(&agent),
            StageWords {
                capture: true,
                could_not_start: "research agent could not start".into(),
                default_failure: "research failed".into(),
                cancelled_notice: Some("Research cancelled.".into()),
                failure_level: NoticeLevel::Error,
                failure_prefix: "research: ".into(),
                failure_suffix: String::new(),
            },
        )
        .await;
        // For queue-creation, we need to determine the outcome
        match exit {
            StageExit::Completed(events) => {
                // The research agent's validation is trivial acceptance, so this
                // stays dead-safe.
                let report = agent.validate(&events).unwrap_or_default();
                record.write(&report);
                Some(report)
            }
            _ => {
                record.write(&serde_json::Value::Null);
                None
            }
        }
    }

    async fn run_multi_agent(
        &self,
        kind: QueueCreation,
        before: &str,
        start: Instant,
        members: &[crate::context::Member],
    ) -> Option<String> {
        // Build the proposer agent first so its prompt can be announced (T12.1).
        let base_agent = opening_agent(kind, true);

        // Member 1 was already announced by the command, so use starts = [start] + announce_members for members[1..]
        let mut starts = vec![start];
        if members.len() > 1 {
            let announced = announce_members(
                self.ctx,
                AgentRole::Research,
                &members[1..],
                &base_agent.user_prompt(),
            )
            .await;
            starts.extend(announced);
        }

        // Run all members as proposers
        let config = ProposalConfig::research();

        let proposals = run_proposals(
            self.ctx,
            AgentRole::Research,
            members,
            &starts,
            before,
            &base_agent,
            config,
        )
        .await;

        match proposals {
            Proposals::Cancelled => None,
            Proposals::AllFailed => None,
            Proposals::Ready(proposals_list) => {
                // Save each proposal with suffix
                for (index, text) in &proposals_list {
                    if let Err(e) = artifact::write_artifact_with_suffix(
                        &self.ctx.current_task_dir(),
                        kind.stem(),
                        text,
                        Some(*index),
                    ) {
                        self.ctx.notice(
                            NoticeLevel::Warning,
                            format!(
                                "cannot write {} proposal for member {}: {}",
                                kind.stem(),
                                index,
                                e
                            ),
                        );
                    }
                }

                // Run the orchestrator with member 1 (index 0)
                let orch_member = &members[0];
                let orch_agent = ResearchQueueAgent::orchestrating(
                    kind == QueueCreation::Bootstrap,
                    &proposals_list,
                );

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
                        capture: true,
                        could_not_start: "research orchestrator could not start".into(),
                        default_failure: "research orchestrator failed".into(),
                        cancelled_notice: Some("Research cancelled.".into()),
                        failure_level: NoticeLevel::Error,
                        failure_prefix: "research orchestrator: ".into(),
                        failure_suffix: String::new(),
                    },
                )
                .await;

                match exit {
                    StageExit::Completed(events) => {
                        let report = orch_agent.validate(&events).unwrap_or_default();
                        record.write(&report);
                        Some(report)
                    }
                    _ => {
                        record.write(&serde_json::Value::Null);
                        None
                    }
                }
            }
        }
    }

    /// Saves the run's research report under the kind's stem. Deliberately
    /// separate from `run`: the caller saves only after the append validation
    /// passed, so a rejected run re-runs rather than being covered by the
    /// reuse window. An empty report warns instead of writing.
    pub(crate) fn save(&self, kind: QueueCreation, report: &str) {
        if report.trim().is_empty() {
            self.ctx.notice(
                NoticeLevel::Warning,
                "the research run returned no report; nothing was saved",
            );
        } else {
            write_research_report(self.ctx, kind.stem(), report);
        }
    }
}
