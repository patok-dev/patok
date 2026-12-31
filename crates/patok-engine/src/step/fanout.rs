//! Multi-agent execution support: member announcement and result collection.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use futures::future::join_all;
use patok_core::event::{AgentRole, AgentSlot, NoticeLevel, SessionOutcome};

use crate::context::{Member, SessionContext};
use crate::step::agent_run::{AgentPrompt, StageExit, StageStart, StageWords, run_stage_inner};

/// The result of one member's execution.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MemberResult {
    /// The member produced a proposal (report).
    Proposal(String),
    /// The member failed.
    Failed,
    /// The member was cancelled.
    Cancelled,
}

/// The collected results of running multiple members.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Proposals {
    /// At least one member was cancelled.
    Cancelled,
    /// All members failed.
    AllFailed,
    /// At least one member succeeded; contains the (index, proposal) pairs in index order.
    Ready(Vec<(u32, String)>),
}

/// Pause once, then announce every member in index order with `AgentSlot::Agent(n)`.
/// Each member's announced prompt (T12.1) is the prompt the member is later sent.
/// Returns the start instants for each member in the same order.
pub(crate) async fn announce_members(
    ctx: &SessionContext,
    role: AgentRole,
    members: &[Member],
    prompt: &str,
) -> Vec<Instant> {
    use crate::context::Pause;

    ctx.pause(Pause::Agent).await;

    members
        .iter()
        .map(|member| {
            let slot = AgentSlot::Agent(member.index);
            ctx.announce_agent(
                role,
                member.provider.slug(),
                member.model.as_deref(),
                prompt,
                Some(slot),
            )
        })
        .collect()
}

/// Collect results from multiple members.
///
/// Returns:
/// - `Proposals::Cancelled` if any member was cancelled
/// - `Proposals::AllFailed` if all members failed
/// - `Proposals::Ready` with proposals in index order if at least one succeeded
pub(crate) fn collect(results: Vec<(u32, MemberResult)>) -> Proposals {
    let mut any_cancelled = false;
    let mut proposals: Vec<(u32, String)> = Vec::new();

    for (index, result) in results {
        match result {
            MemberResult::Proposal(proposal) => {
                proposals.push((index, proposal));
            }
            MemberResult::Cancelled => {
                any_cancelled = true;
            }
            MemberResult::Failed => {}
        }
    }

    if any_cancelled {
        return Proposals::Cancelled;
    }

    if proposals.is_empty() {
        return Proposals::AllFailed;
    }

    // Sort by index for deterministic order
    proposals.sort_by_key(|(index, _)| *index);
    Proposals::Ready(proposals)
}

/// The word-specific configuration for run_proposals.
#[derive(Clone)]
pub(crate) struct ProposalConfig {
    word: &'static str,
    capture: bool,
    cancelled_notice: Option<String>,
    all_failed: (NoticeLevel, String),
    failure_level: NoticeLevel,
    failure_prefix: String,
    failure_suffix: String,
}

impl ProposalConfig {
    pub(crate) fn discovery() -> Self {
        Self {
            word: "discovery",
            capture: true,
            cancelled_notice: None,
            all_failed: (
                NoticeLevel::Error,
                "discovery all agents failed".to_string(),
            ),
            failure_level: NoticeLevel::Warning,
            failure_prefix: "discovery agent ".to_string(),
            failure_suffix: "; skipping".to_string(),
        }
    }

    pub(crate) fn research() -> Self {
        Self {
            word: "research",
            capture: true,
            cancelled_notice: None,
            all_failed: (
                NoticeLevel::Warning,
                "research all agents failed".to_string(),
            ),
            failure_level: NoticeLevel::Warning,
            failure_prefix: "research agent ".to_string(),
            failure_suffix: "; skipping".to_string(),
        }
    }

    /// Configuration for per-task research fanout.
    pub(crate) fn task_research(task_id: &str) -> Self {
        Self {
            word: "research",
            capture: true,
            cancelled_notice: Some("Research cancelled; nothing committed.".to_string()),
            all_failed: (
                NoticeLevel::Warning,
                format!("research for {task_id}: all agents failed; continuing without a report"),
            ),
            failure_level: NoticeLevel::Warning,
            failure_prefix: format!("research for {task_id}: agent"),
            failure_suffix: "; skipping".to_string(),
        }
    }

    /// Configuration for plan fanout.
    pub(crate) fn plan(task_id: &str) -> Self {
        Self {
            word: "plan",
            capture: true,
            cancelled_notice: Some("Plan cancelled; nothing committed.".to_string()),
            all_failed: (
                NoticeLevel::Error,
                format!("plan for {task_id}: all agents failed"),
            ),
            failure_level: NoticeLevel::Error,
            failure_prefix: format!("plan for {task_id}: agent"),
            failure_suffix: String::new(),
        }
    }

    fn word(&self) -> &'static str {
        self.word
    }
}

/// Runs proposals from multiple agents for discovery or queue creation.
/// Each agent runs in parallel as a read-only proposer and returns proposals as their final message.
/// The function then discards any changes made to the task file by the proposers.
///
/// Arguments:
/// - `ctx`: The session context
/// - `role`: The agent role (Discovery or Research)
/// - `members`: The members to run as proposers
/// - `starts`: The start instants for each member (must be in same order as members)
/// - `before`: The task file content before the proposals started
/// - `agent`: The base agent to use for building prompts
/// - `config`: The proposal configuration (discovery or research)
///
/// Returns:
/// - `Proposals::Ready` with proposals if at least one member succeeded
/// - `Proposals::Cancelled` if any member was cancelled or the context was cancelled
/// - `Proposals::AllFailed` if all members failed or if discard_changes failed
pub(crate) async fn run_proposals(
    ctx: &SessionContext,
    role: AgentRole,
    members: &[Member],
    starts: &[Instant],
    before: &str,
    agent: &impl crate::agents::Agent,
    config: ProposalConfig,
) -> Proposals {
    // T29.3: the members are announced (here or by the caller, which for
    // queue creation announced member 1 earlier), so the main stream gets
    // one waiting line with the full member count. Every caller reaches
    // this only with two or more members, so a single-agent step never
    // emits it.
    ctx.awaiting_members(members.len() as u32);

    let sequence = AtomicU32::new(ctx.next_sequence_number());

    // Run all members in parallel
    let mut futures = Vec::new();
    for (i, member) in members.iter().enumerate() {
        let start_opt = starts.get(i).copied();
        let seq = sequence.fetch_add(1, Ordering::Relaxed);
        let config_clone = config.clone();
        let role_clone = role;

        let future = async move {
            let slot = AgentSlot::Agent(member.index);
            let mut prompt = AgentPrompt::of(agent);
            prompt.slot = Some(slot);

            let start = start_opt.unwrap_or_else(|| {
                ctx.announce_agent(
                    role_clone,
                    member.provider.slug(),
                    member.model.as_deref(),
                    &prompt.prompt,
                    Some(slot),
                )
            });

            // Build the failure prefix with the actual agent number
            let failure_prefix = format!("{} {}: ", config_clone.failure_prefix, member.index);
            let words = StageWords {
                capture: config_clone.capture,
                could_not_start: format!(
                    "{} {} could not start",
                    config_clone.failure_prefix, member.index
                ),
                default_failure: format!("{} failed", config_clone.word),
                cancelled_notice: config_clone.cancelled_notice.clone(),
                failure_level: config_clone.failure_level,
                failure_prefix,
                failure_suffix: config_clone.failure_suffix.clone(),
            };

            let (exit, record) = run_stage_inner(
                ctx,
                &member.provider,
                member.model.as_deref(),
                StageStart::Announced(start),
                role_clone,
                prompt,
                words,
                seq,
            )
            .await;

            // T29.1: report the member's outcome as soon as it ends, so the
            // shell can close the tab group once every member has reported. A
            // completed session with blank captured text counts as failed.
            let outcome = match &exit {
                StageExit::Completed(events) => {
                    if crate::agents::captured_text(events).trim().is_empty() {
                        SessionOutcome::Failed
                    } else {
                        SessionOutcome::Finished
                    }
                }
                StageExit::Cancelled => SessionOutcome::Cancelled,
                StageExit::Failed => SessionOutcome::Failed,
            };
            ctx.member_finished(member.index, outcome);

            (member.index, exit, record)
        };

        futures.push(future);
    }

    let results = join_all(futures).await;

    // Collect results and write result records
    let mut collected_results: Vec<(u32, MemberResult)> = Vec::new();
    let mut any_cancelled = false;
    let mut all_failed = true;
    let mut proposals: Vec<(u32, String)> = Vec::new();

    for (index, exit, record) in results {
        match exit {
            StageExit::Completed(events) => {
                let text = crate::agents::captured_text(&events);
                record.write(&text);

                if !text.trim().is_empty() {
                    proposals.push((index, text.clone()));
                    all_failed = false;
                    collected_results.push((index, MemberResult::Proposal(text)));
                } else {
                    ctx.notice(
                        NoticeLevel::Warning,
                        format!(
                            "{} agent {} returned blank text; skipping",
                            config.word, index
                        ),
                    );
                    collected_results.push((index, MemberResult::Failed));
                }
            }
            StageExit::Cancelled => {
                any_cancelled = true;
                collected_results.push((index, MemberResult::Cancelled));
            }
            StageExit::Failed => {
                collected_results.push((index, MemberResult::Failed));
            }
        }
    }

    // Step 1: Call discard_changes(before)
    match ctx.discard_changes(before).await {
        Ok(changed) => {
            if changed {
                ctx.notice(
                    NoticeLevel::Warning,
                    format!(
                        "A proposing {} agent changed the task file; the change was discarded.",
                        config.word
                    ),
                );
                ctx.reconcile();
            }
        }
        Err(e) => {
            ctx.notice(
                NoticeLevel::Error,
                format!("Error discarding {} proposer changes: {}", config.word, e),
            );
            return Proposals::AllFailed;
        }
    }

    // Step 2: Check if any member was cancelled or context was cancelled
    if any_cancelled || ctx.cancel_token().is_cancelled() {
        if let Some(notice) = &config.cancelled_notice {
            ctx.notice(NoticeLevel::Warning, notice.clone());
        } else {
            let capitalized = format!(
                "{}{}",
                config.word().chars().next().unwrap().to_uppercase(),
                &config.word()[1..]
            );
            ctx.notice(NoticeLevel::Warning, format!("{} cancelled.", capitalized));
        }
        return Proposals::Cancelled;
    }

    // Step 3: Check if all members failed
    if all_failed || proposals.is_empty() {
        let (level, message) = &config.all_failed;
        ctx.notice(*level, message.clone());
        return Proposals::AllFailed;
    }

    // Step 4: Return Ready with proposals
    Proposals::Ready(proposals)
}

/// Helper function to run proposals for research and plan steps.
/// Announces members, reads the task file, and runs proposals.
pub(crate) async fn propose(
    ctx: &SessionContext,
    role: AgentRole,
    members: &[Member],
    agent: impl crate::agents::Agent,
    config: ProposalConfig,
) -> Proposals {
    // Announce all members with the prompt they will each be sent (T12.1).
    let starts = announce_members(ctx, role, members, &agent.user_prompt()).await;

    // Read the task file content after the announce pause
    // This narrows the window in which an outside edit could be reverted
    let before = match ctx.read_before().await {
        Some(content) => content,
        None => {
            ctx.notice(
                NoticeLevel::Error,
                format!("could not read task file for {} fanout", config.word),
            );
            // The members were announced but never run; report each as
            // failed so the shell closes the tab group (T29.1).
            for member in members {
                ctx.member_finished(member.index, SessionOutcome::Failed);
            }
            return Proposals::AllFailed;
        }
    };

    run_proposals(ctx, role, members, &starts, &before, &agent, config).await
}

/// Helper function to save member reports with suffixes.
pub(crate) fn save_member_reports(ctx: &SessionContext, prefix: &str, proposals: &[(u32, String)]) {
    for (index, text) in proposals {
        if let Err(e) = crate::artifact::write_artifact_with_suffix(
            &ctx.current_task_dir(),
            prefix,
            text,
            Some(*index),
        ) {
            ctx.notice(
                NoticeLevel::Warning,
                format!(
                    "cannot write {prefix} member report for agent {index}: {}",
                    e.error
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_empty_is_all_failed() {
        assert_eq!(collect(vec![]), Proposals::AllFailed);
    }

    #[test]
    fn collect_all_failed_is_all_failed() {
        let results = vec![
            (1, MemberResult::Failed),
            (2, MemberResult::Failed),
            (3, MemberResult::Failed),
        ];
        assert_eq!(collect(results), Proposals::AllFailed);
    }

    #[test]
    fn collect_one_success_is_ready_sorted() {
        let results = vec![
            (3, MemberResult::Failed),
            (1, MemberResult::Proposal("prop1".into())),
            (2, MemberResult::Failed),
        ];
        assert_eq!(
            collect(results),
            Proposals::Ready(vec![(1, "prop1".into())])
        );
    }

    #[test]
    fn collect_multiple_success_is_ready_sorted() {
        let results = vec![
            (3, MemberResult::Proposal("prop3".into())),
            (1, MemberResult::Proposal("prop1".into())),
            (2, MemberResult::Proposal("prop2".into())),
        ];
        assert_eq!(
            collect(results),
            Proposals::Ready(vec![
                (1, "prop1".into()),
                (2, "prop2".into()),
                (3, "prop3".into()),
            ])
        );
    }

    #[test]
    fn collect_any_cancelled_is_cancelled() {
        let results = vec![
            (1, MemberResult::Proposal("prop1".into())),
            (2, MemberResult::Cancelled),
            (3, MemberResult::Proposal("prop3".into())),
        ];
        assert_eq!(collect(results), Proposals::Cancelled);
    }

    #[test]
    fn collect_all_cancelled_is_cancelled() {
        let results = vec![(1, MemberResult::Cancelled), (2, MemberResult::Cancelled)];
        assert_eq!(collect(results), Proposals::Cancelled);
    }

    #[test]
    fn collect_cancelled_and_failed_is_cancelled() {
        let results = vec![(1, MemberResult::Cancelled), (2, MemberResult::Failed)];
        assert_eq!(collect(results), Proposals::Cancelled);
    }
}
