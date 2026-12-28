//! The per-task plan step: the plan gate, its one retry and the plan file.

use patok_core::event::{AgentRole, AgentSlot, NoticeLevel};
use patok_core::task::Task;

use crate::agents::{Agent, PlanAgent};
use crate::artifact;
use crate::context::SessionContext;
use crate::pipeline::group::{SavedGroupRecord, group_tasks};
use crate::step::agent_run::{AgentPrompt, StageExit, StageStart, StageWords, run_stage};
use crate::step::fanout::{ProposalConfig, Proposals, propose, save_member_reports};
use crate::step::research::group_preamble;
use serde::Serialize;

/// The outcome of one task's plan step (T10.1).
#[derive(Debug, Serialize)]
pub(crate) enum PlanOutcome {
    /// The plan gate accepted this plan text.
    Accepted(String),
    /// The plan gate accepted this group plan text.
    AcceptedGroup(String),
    /// The plan could not be produced, or was rejected twice; the reason was reported.
    Failed,
    /// The plan session was cancelled.
    Cancelled,
}

/// The per-task plan step (T10.1): one plan session with the read-only allowlist,
/// whose captured plan must pass the plan gate. On rejection the plan is retried once
/// with a prompt carrying the rejected plan and the reason; a plan rejected twice
/// fails the task. The shell is told the planner is the active agent for the whole
/// step (T11.1). `research` is the prior research report, when one exists (T68.1).
pub(crate) struct PlanStep<'a> {
    ctx: &'a SessionContext,
}

impl<'a> PlanStep<'a> {
    pub(crate) fn new(ctx: &'a SessionContext) -> Self {
        Self { ctx }
    }

    /// Returns `Some(number)` when groupwise plan is on and `task` has a group number.
    fn group_number(&self, task: &Task) -> Option<String> {
        self.ctx
            .settings()
            .groupwise_plan
            .then(|| task.group_number().map(|s| s.to_string()))
            .flatten()
    }

    /// Returns the saved group plan record if it covers the given task.
    fn reusable(&self, task: &Task) -> Option<String> {
        let number = self.group_number(task)?;
        let path = self.ctx.group_plan_path(&number);
        SavedGroupRecord::load(&path).and_then(|saved| {
            if saved.covers(task) {
                Some(saved.text)
            } else {
                None
            }
        })
    }

    /// Whether `run` would start a plan session for `task`.
    pub(crate) fn runs_session(&self, task: &Task) -> bool {
        self.reusable(task).is_none()
    }

    pub(crate) async fn run(&self, task: &Task, research: Option<&str>) -> PlanOutcome {
        // Check if we can reuse a group plan
        if let Some(plan_text) = self.reusable(task) {
            self.ctx.notice(
                NoticeLevel::Info,
                format!("Reusing the group plan for {}.", task.id),
            );
            return PlanOutcome::AcceptedGroup(plan_text);
        }

        // Check if we're in group mode
        let group_number = self.group_number(task);
        let is_group_mode = group_number.is_some();

        // Get the group tasks before the session starts, so the saved hashes match what the planner saw
        let group_tasks_list = group_number
            .as_ref()
            .map(|n| {
                let all_pending = self.ctx.pending_tasks();
                group_tasks(all_pending, task, n)
            })
            .unwrap_or_default();

        // Strip the group preamble from research for group mode
        let research_for_agent = if is_group_mode {
            if let Some(r) = research {
                if let Some(number) = &group_number {
                    let preamble = group_preamble(number, &task.id);
                    if r.starts_with(&preamble) {
                        Some(r[preamble.len()..].to_string())
                    } else {
                        Some(r.to_string())
                    }
                } else {
                    Some(r.to_string())
                }
            } else {
                None
            }
        } else {
            research.map(String::from)
        };

        let mut agent = if is_group_mode {
            PlanAgent::group(
                task,
                group_tasks_list.clone(),
                research_for_agent.as_deref(),
            )
        } else {
            PlanAgent::new(task, research_for_agent.as_deref())
        };

        // Check if we have multiple planner agents configured
        let members = self.ctx.members(AgentRole::Planner);
        let mut prompt_slot = None;

        if let Some(ref members) = members
            && members.len() >= 2
        {
            // Multi-agent planning with proposers and orchestrator
            let prefix = if is_group_mode {
                format!("group-{}", group_number.as_ref().unwrap())
            } else {
                task.id.clone()
            };

            let base_agent = agent.clone_or_rebuild().proposing();
            match propose(
                self.ctx,
                AgentRole::Planner,
                members,
                base_agent,
                ProposalConfig::plan(&task.id),
            )
            .await
            {
                Proposals::Cancelled => return PlanOutcome::Cancelled,
                Proposals::AllFailed => return PlanOutcome::Failed,
                Proposals::Ready(list) => {
                    // Save member plans with suffixes
                    save_member_reports(self.ctx, &format!("{}-plan", prefix), &list);
                    prompt_slot = Some(AgentSlot::Orchestrator);
                    agent = agent.orchestrating(&list);
                }
            }
        }

        let (provider, model) = self.ctx.for_role(agent.role());

        for attempt in 1..=2 {
            // Every attempt is one planner session with its own timing, so a retried
            // plan leaves its own finished line (T42.1) and starting line (T78.1).
            let mut prompt = AgentPrompt::of(&agent);
            prompt.slot = prompt_slot;

            let failure_prefix = if is_group_mode {
                format!("plan for group {}: ", group_number.as_ref().unwrap())
            } else {
                format!("plan for {}: ", task.id)
            };

            let (exit, record) = run_stage(
                self.ctx,
                &provider,
                model.as_deref(),
                StageStart::Announce,
                agent.role(),
                prompt,
                StageWords {
                    capture: true,
                    could_not_start: format!("plan agent could not start for {}", task.id),
                    default_failure: "plan failed".into(),
                    cancelled_notice: Some("Plan cancelled; nothing committed.".into()),
                    failure_level: NoticeLevel::Error,
                    failure_prefix,
                    failure_suffix: String::new(),
                },
            )
            .await;
            let events = match exit {
                StageExit::Cancelled => {
                    let outcome = PlanOutcome::Cancelled;
                    record.write(&outcome);
                    return outcome;
                }
                StageExit::Failed => {
                    let outcome = PlanOutcome::Failed;
                    record.write(&outcome);
                    return outcome;
                }
                StageExit::Completed(events) => events,
            };
            match agent.validate(&events) {
                Ok(text) => {
                    // In group mode, save the group plan record
                    if is_group_mode {
                        let number = group_number.as_ref().unwrap();
                        // Write the readable copy
                        write_plan_file(self.ctx, &format!("group-{number}"), &text);
                        // Save the record
                        let covered: Vec<(String, String)> = group_tasks_list
                            .iter()
                            .map(|t| (t.id.clone(), t.description_hash()))
                            .collect();
                        let saved = SavedGroupRecord {
                            covered,
                            text: text.clone(),
                        };
                        let path = self.ctx.group_plan_path(number);
                        if let Err(error) = saved.save(&path) {
                            self.ctx.notice(
                                NoticeLevel::Warning,
                                format!(
                                    "cannot write group plan record {}: {error}",
                                    path.display()
                                ),
                            );
                        }
                        let outcome = PlanOutcome::AcceptedGroup(text);
                        record.write(&outcome);
                        return outcome;
                    } else {
                        let outcome = PlanOutcome::Accepted(text.clone());
                        write_plan_file(self.ctx, &task.id, &text);
                        record.write(&outcome);
                        return outcome;
                    }
                }
                Err(reason) if attempt == 2 => {
                    self.ctx.notice(
                        NoticeLevel::Error,
                        format!(
                            "{}: the plan was rejected twice ({reason}); the task was not built",
                            task.id
                        ),
                    );
                    let outcome = PlanOutcome::Failed;
                    record.failure(reason.clone()).write(&outcome);
                    return outcome;
                }
                Err(reason) => {
                    // First rejection: write record with Rejected outcome and retry
                    record
                        .failure(reason.clone())
                        .write(&serde_json::json!({ "Rejected": reason }));
                    agent = agent.retry(&events, &reason);
                }
            }
        }
        unreachable!("the plan step returns within its two attempts")
    }
}

/// Writes the accepted plan to the task directory as
/// `<task id>-<timestamp>.md` (T10.1).
fn write_plan_file(ctx: &SessionContext, task_id: &str, plan: &str) {
    let dir = ctx.current_task_dir();
    match artifact::write_artifact(&dir, &format!("{task_id}-plan"), plan) {
        Ok(path) => ctx.notice(
            NoticeLevel::Info,
            format!("Plan written to {}", path.display()),
        ),
        Err(e) => ctx.notice(
            NoticeLevel::Warning,
            format!("cannot write {}: {}", e.path.display(), e.error),
        ),
    }
}
