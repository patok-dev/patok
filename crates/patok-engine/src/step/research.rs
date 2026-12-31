//! The per-task research step and the research-report helpers it shares
//! with the queue-creation research step. Groupwise research (one report per
//! group of tasks with the same leading number) is implemented here.

use patok_core::complexity::{self, Complexity};
use patok_core::event::{AgentRole, AgentSlot, NoticeLevel};
use patok_core::task::Task;

use crate::agents::{Agent, ResearchAgent};
use crate::artifact;
use crate::context::SessionContext;
use crate::pipeline::group::{SavedGroupRecord, group_tasks};
use crate::step::agent_run::{AgentPrompt, StageExit, StageStart, StageWords, run_stage};
use crate::step::fanout::{ProposalConfig, Proposals, propose, save_member_reports};
use serde::Serialize;

/// How long a research report on disk stays reusable across restarts.
pub(crate) const RESEARCH_REUSE_SECS: u64 = 600;

/// The outcome of one task's research step (T68.1).
#[derive(Debug, Serialize)]
pub(crate) enum ResearchOutcome {
    /// A report exists: fresh from a session or reused from disk.
    Report(String),
    /// The step was skipped (a Simple task with the key on).
    Skipped,
    /// The research session failed; the pipeline continues without a report
    ///.
    Failed,
    /// The research session was cancelled.
    Cancelled,
}

/// The per-task research step (T68.1): one research
/// session with the research allowlist runs before the task is planned. A
/// report on disk younger than ten minutes is reused without a session
/// (across restarts); a Simple-classified task skips the step when the
/// `skip_research_for_simple` key is on. When `groupwise_research` is on
/// and the task has a group number, one session runs for the entire group
/// (all pending tasks with that number) before its first task, and the
/// report is reused for the group's other tasks, with a preamble noting
/// the group coverage. A failed session is non-blocking (the pipeline
/// continues without a report); a cancelled one ends the task. The shell
/// is told the research agent is active for the whole step (T11.1).
pub(crate) struct ResearchStep<'a> {
    ctx: &'a SessionContext,
}

impl<'a> ResearchStep<'a> {
    pub(crate) fn new(ctx: &'a SessionContext) -> Self {
        Self { ctx }
    }

    /// Returns `Some(number)` when groupwise research is on and `task` has a group number.
    fn group_number(&self, task: &Task) -> Option<String> {
        self.ctx
            .settings()
            .groupwise_research
            .then(|| task.group_number().map(|s| s.to_string()))
            .flatten()
    }

    /// Returns the pending tasks of the given group number, in file order.
    /// The current task is included and appears once using the passed-in object.
    fn group_tasks(&self, task: &Task, number: &str) -> Vec<Task> {
        let all_pending = self.ctx.pending_tasks();
        group_tasks(all_pending, task, number)
    }

    /// The outcome when no session runs: a reusable report or the Simple
    /// skip. Pure: no notices, no writes, so `run` can redo it as its first
    /// check.
    fn without_session(&self, task: &Task) -> Option<ResearchOutcome> {
        // Groupwise research mode: try to reuse the group report first.
        if let Some(number) = self.group_number(task) {
            let path = self.ctx.group_research_path(&number);
            if let Some(saved) = SavedGroupRecord::load(&path)
                && saved.covers(task)
            {
                // Prepend the group context preamble
                let preamble = group_preamble(&number, &task.id);
                return Some(ResearchOutcome::Report(preamble + &saved.text));
            }
            // Group mode but no reusable report: check if we should skip
            let group_tasks = self.group_tasks(task, &number);
            if self.ctx.settings().skip_research_for_simple
                && group_tasks
                    .iter()
                    .all(|t| complexity::classify(&t.description) == Complexity::Simple)
            {
                return Some(ResearchOutcome::Skipped);
            }
            return None;
        }

        // Standard per-task mode: reuse per-task report or skip for simple.
        if let Some(report) = reusable_research_report(self.ctx, &task.id) {
            return Some(ResearchOutcome::Report(report));
        }
        if self.ctx.settings().skip_research_for_simple
            && complexity::classify(&task.description) == Complexity::Simple
        {
            return Some(ResearchOutcome::Skipped);
        }
        None
    }

    /// Whether `run` would start a research session for `task` (the build
    /// pipeline asks before its research-tile update; the check is
    /// deterministic next to `run`'s own). In group mode, a reused report
    /// leaves the tile inactive but still counts as `R` (the report is
    /// returned with the group preamble).
    pub(crate) fn runs_session(&self, task: &Task) -> bool {
        self.without_session(task).is_none()
    }

    pub(crate) async fn run(&self, task: &Task) -> ResearchOutcome {
        if let Some(outcome) = self.without_session(task) {
            if let ResearchOutcome::Report(_) = outcome {
                self.ctx.notice(
                    NoticeLevel::Info,
                    format!("Reusing the research report for {}.", task.id),
                );
            }
            return outcome;
        }

        // Check if we're in group mode
        let group_number = self.group_number(task);
        let is_group_mode = group_number.is_some();

        // Get the group tasks before the session starts, so the saved hashes match what the agent saw
        let group_tasks = group_number
            .as_ref()
            .map(|n| self.group_tasks(task, n))
            .unwrap_or_default();

        let agent = if is_group_mode {
            ResearchAgent::group(group_tasks.clone())
        } else {
            ResearchAgent::new(task)
        };

        // Check if we have multiple research agents configured
        let members = self.ctx.members(AgentRole::Research);

        let mut prompt_slot = None;
        let agent = if let Some(ref members) = members
            && members.len() >= 2
        {
            // Multi-agent research with proposers and orchestrator
            // Use the cloned agent in proposer mode
            let base_agent = agent.clone_or_rebuild().proposing();
            let prefix = if is_group_mode {
                format!("group-{}", group_number.as_ref().unwrap())
            } else {
                task.id.clone()
            };

            match propose(
                self.ctx,
                AgentRole::Research,
                members,
                base_agent,
                ProposalConfig::task_research(&task.id),
            )
            .await
            {
                Proposals::Cancelled => return ResearchOutcome::Cancelled,
                Proposals::AllFailed => return ResearchOutcome::Failed,
                Proposals::Ready(list) => {
                    // Save member reports with suffixes
                    save_member_reports(self.ctx, &format!("{}-research", prefix), &list);
                    prompt_slot = Some(AgentSlot::Orchestrator);
                    agent.orchestrating(&list)
                }
            }
        } else {
            agent
        };

        let (provider, model) = self.ctx.for_role(agent.role());
        let mut prompt = AgentPrompt::of(&agent);
        prompt.slot = prompt_slot;

        let failure_prefix = if is_group_mode {
            format!("research for group {}: ", group_number.as_ref().unwrap())
        } else {
            format!("research for {}: ", task.id)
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
                could_not_start: format!("research agent could not start for {}", task.id),
                default_failure: "research failed".into(),
                cancelled_notice: Some("Research cancelled; nothing committed.".into()),
                failure_level: NoticeLevel::Warning,
                failure_prefix,
                failure_suffix: "; continuing without a report".into(),
            },
        )
        .await;
        let events = match exit {
            StageExit::Cancelled => {
                let outcome = ResearchOutcome::Cancelled;
                record.write(&outcome);
                return outcome;
            }
            StageExit::Failed => {
                let outcome = ResearchOutcome::Failed;
                record.write(&outcome);
                return outcome;
            }
            StageExit::Completed(events) => events,
        };
        // The research agent's validation is trivial acceptance, so this arm
        // cannot fire; it stays dead-safe.
        let Ok(report) = agent.validate(&events) else {
            let outcome = ResearchOutcome::Failed;
            record.failure("validation failed").write(&outcome);
            return outcome;
        };
        if report.trim().is_empty() {
            self.ctx.notice(
                NoticeLevel::Warning,
                format!(
                    "research for {} returned no report; continuing without one",
                    task.id
                ),
            );
            let outcome = ResearchOutcome::Failed;
            record.failure("empty report").write(&outcome);
            return outcome;
        }

        // In group mode, save both the task directory report and the shared group report
        if is_group_mode {
            let number = group_number.as_ref().unwrap();
            // Write the readable copy to the task directory
            write_research_report(self.ctx, &format!("group-{number}"), &report);
            // Save the group report with the covered task hashes
            let covered: Vec<(String, String)> = group_tasks
                .iter()
                .map(|t| (t.id.clone(), t.description_hash()))
                .collect();
            let saved = SavedGroupRecord {
                covered,
                text: report.clone(),
            };
            let path = self.ctx.group_research_path(number);
            if let Err(error) = saved.save(&path) {
                self.ctx.notice(
                    NoticeLevel::Warning,
                    format!(
                        "cannot write group research record {}: {error}",
                        path.display()
                    ),
                );
            }
            // Return the report with the group preamble
            let preamble = format!(
                "This report covers all pending tasks of group {} at once. \
Your task is only {}; use what bears on it.\n\n",
                number, task.id
            );
            let outcome = ResearchOutcome::Report(preamble + &report);
            record.write(&outcome);
            outcome
        } else {
            write_research_report(self.ctx, &task.id, &report);
            let outcome = ResearchOutcome::Report(report);
            record.write(&outcome);
            outcome
        }
    }
}

/// The newest research report of `stem` on disk whose filename timestamp
/// is younger than the reuse window, or `None`.
/// The stem is a task ID for the per-task research step and `bootstrap` /
/// `scan` for the queue-creation runs (T69.1).
pub(crate) fn reusable_research_report(ctx: &SessionContext, stem: &str) -> Option<String> {
    let dir = ctx.current_task_dir();
    let path =
        artifact::newest_artifact(&dir, &format!("{stem}-research"), Some(RESEARCH_REUSE_SECS))?;
    std::fs::read_to_string(path).ok()
}

/// Writes the research report to the task directory as
/// `<stem>-<timestamp>.md` (T68.1; the queue-creation runs use
/// their kind's stem, T69.1).
pub(crate) fn write_research_report(ctx: &SessionContext, stem: &str, report: &str) {
    let dir = ctx.current_task_dir();
    match artifact::write_artifact(&dir, &format!("{stem}-research"), report) {
        Ok(path) => ctx.notice(
            NoticeLevel::Info,
            format!("Research report written to {}", path.display()),
        ),
        Err(e) => ctx.notice(
            NoticeLevel::Warning,
            format!("cannot write {}: {}", e.path.display(), e.error),
        ),
    }
}

/// Returns the group preamble for the given group number and task ID.
pub(crate) fn group_preamble(number: &str, task_id: &str) -> String {
    format!(
        "This report covers all pending tasks of group {} at once. \
Your task is only {}; use what bears on it.\n\n",
        number, task_id
    )
}
