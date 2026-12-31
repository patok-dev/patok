//! The per-task review step: the skip rules, the reviewer sessions, the
//! verdict, the review file and the learned-confidence store.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use futures::future::join_all;
use patok_core::complexity::{self, Complexity};
use patok_core::event::{AgentRole, AgentSlot, NoticeLevel, SessionOutcome};
use patok_core::task::Task;
use patok_providers::Provider;

use crate::agents::{
    self, Agent, FileReviewerAgent, Findings, ReviewConfidence, ReviewMaterial, ReviewerAgent,
    SkipInputs, Verdict, compute_verdict, fix_description, is_generated, merge_findings,
    parse_report, skip_review, verdict_over,
};
use crate::artifact;
use crate::context::{Member, SessionContext};
use crate::pipeline::group::{GroupFixRecord, OpenGroup, group_deferred};
use crate::step::agent_run::{
    AgentPrompt, ResultRecord, StageExit, StageStart, StageWords, run_stage, run_stage_inner,
};
use crate::step::fanout::{MemberResult, Proposals, announce_members, collect};
use crate::step::review_scope;
use serde::Serialize;

/// Formats an AgentSlot for display: "2" for Agent(2), "orchestrator" for Orchestrator.
fn slot_display(slot: AgentSlot) -> String {
    match slot {
        AgentSlot::Agent(n) => n.to_string(),
        AgentSlot::Orchestrator => "orchestrator".to_string(),
    }
}

/// Session parameters for running a reviewer.
pub(crate) struct Reviewer<'a> {
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) model: Option<String>,
    pub(crate) slot: Option<AgentSlot>,
    pub(crate) sequence: Option<&'a AtomicU32>,
    pub(crate) announced: Option<Instant>,
}

impl<'a> Reviewer<'a> {
    pub(crate) fn new(
        provider: Arc<dyn Provider>,
        model: Option<String>,
        slot: Option<AgentSlot>,
        sequence: Option<&'a AtomicU32>,
        announced: Option<Instant>,
    ) -> Self {
        Self {
            provider,
            model,
            slot,
            sequence,
            announced,
        }
    }
}

/// The largest git diff the reviewer prompt carries:
/// 50 KB; a larger or empty diff falls back to the changed-file list.
const DIFF_LIMIT_BYTES: usize = 50 * 1024;

/// Whether a review runs multipass: the threshold is on and the reviewable
/// file count exceeds it. Factored out so the announce path and the run path
/// cannot drift (T12.1).
fn needs_multipass(ctx: &SessionContext, reviewable: &[String]) -> bool {
    ctx.settings().review_multipass_threshold > 0
        && reviewable.len() as u64 > ctx.settings().review_multipass_threshold
}

/// The first prompt a review member will be sent (T12.1): with multipass that
/// is the first per-file reviewer's prompt, otherwise the combined reviewer's.
/// Used for the announce so the printed prompt equals the sent one.
fn first_review_prompt(
    ctx: &SessionContext,
    task: &Task,
    material: &ReviewMaterial,
    reviewable: &[String],
    changed: &[String],
    diff: Option<&str>,
) -> String {
    if needs_multipass(ctx, reviewable) {
        FileReviewerAgent::new(task, &reviewable[0], 1).user_prompt()
    } else {
        ReviewerAgent::combined(
            task,
            material,
            changed,
            diff,
            1,
            (
                ctx.settings().review_task_severity,
                ctx.settings().confidence_threshold,
            ),
        )
        .user_prompt()
    }
}

/// The build claims prerequisite gate: a claims text under
/// this many bytes warns and the reviewer falls back to the plan and files.
pub(crate) const CLAIMS_MIN_BYTES: usize = 10;

/// The outcome of one task's review step. A passed or skipped review
/// carries whether the task was group-deferred: the deferral is not the
/// group's last task, so the caller keeps the group's record open for its
/// real last task; only a passed or skipped review closes the group.
#[derive(Debug, Serialize)]
pub(crate) enum ReviewOutcome {
    /// The review passed: the task is validated.
    Passed { deferred: bool },
    /// Qualifying findings are covered by R tasks in the task's group: the task
    /// is done, the group stays open.
    TasksAdded,
    /// The review failed: a stage failure with suggestions, leading to WIP.
    Failed,
    /// A reviewer session was cancelled.
    Cancelled,
    /// Skipped by one of the spec's skip rules; the reason was recorded
    /// with the skip notice, and any skip treats the task as validated.
    Skipped { deferred: bool },
}

/// The outcome of the reviewer sessions of one review.
enum ReviewRun {
    /// The final review report, its computed verdict, and its result record.
    Outcome(agents::ReviewOutcome, Box<ResultRecord>),
    /// The reviewer session failed: a missing report counts as one HIGH finding.
    Failed,
    /// A reviewer session was cancelled.
    Cancelled,
}

/// How one reviewer session ended other than completing: a cancelled or
/// failed session, before the agent's own validation.
enum ReviewExit {
    Cancelled,
    Failed,
}

/// The per-task review step: decides by the skip
/// rules in precedence order -- each recorded with its reason and every
/// skip treating the task as validated -- and, when it runs, drives the
/// fresh-context read-only reviewer sessions, then computes the verdict,
/// writes the review file, records the learned-confidence outcome and turns
/// qualifying findings into R tasks. `plan` and `claims` are the prior plan and
/// build-claims artifacts the build flow hands it (`claims` comes from the
/// build step, not from disk, section 11), `group_plan` says the plan covers
/// the whole group, and `group_base` is the SHA the groupwise-review group
/// diffs across. The step sets no tiles and does not
/// close the group: both are the caller's. No crash-recovery checkpoint is
/// written for the step.
pub(crate) struct ReviewStep<'a> {
    ctx: &'a SessionContext,
}

impl<'a> ReviewStep<'a> {
    pub(crate) fn new(ctx: &'a SessionContext) -> Self {
        Self { ctx }
    }

    pub(crate) async fn run(
        &self,
        task: &Task,
        plan: Option<&str>,
        claims: Option<&str>,
        group_plan: bool,
        group_base: Option<&str>,
        review_dir: &std::path::Path,
    ) -> ReviewOutcome {
        let ctx = self.ctx;
        let complexity = complexity::classify(&task.description);
        // The skip decision, recorded with its reason.
        let pending_after: Vec<String> = ctx.pending_ids();
        let confidence = ReviewConfidence::load(ctx.review_confidence_path());
        // The raw deferral decides the group's close beside the skip rule:
        // the group deferral is not the group's last task, and its skip is
        // not a completed review.
        let deferred = group_deferred(&task.id, &pending_after);
        // The tasks this review covers besides the current one (SPEC section
        // 10): only a groupwise review that is not deferred covers a group,
        // and only when the open-group record for this group number names
        // other members still in the task file. Computed before the skip
        // decision so the skip rules can see the coverage too.
        let open_group = if ctx.settings().groupwise_review && !deferred {
            OpenGroup::load(ctx.open_group_path())
                .filter(|record| task.group_number().as_ref() == Some(&record.number))
        } else {
            None
        };
        let covered = match &open_group {
            Some(record) => match crate::task_list::file::load(ctx.task_file()) {
                Ok(file_tasks) => review_scope::covered_tasks(record, &file_tasks, task),
                Err(error) => {
                    ctx.notice(
                        NoticeLevel::Warning,
                        format!("cannot read the task file for the group review scope: {error}"),
                    );
                    Vec::new()
                }
            },
            None => Vec::new(),
        };
        // The group's last R task.
        let last_fix_task = task.origin == Some('R') && !deferred;
        let inputs = SkipInputs {
            review_in_loop: ctx.settings().review_in_loop,
            group_deferred: ctx.settings().groupwise_review && deferred,
            skip_review_for_simple: ctx.settings().skip_review_for_simple,
            complexity: Some(complexity),
            builder_clean: true,
            review_confidence_threshold: ctx.settings().review_confidence_threshold,
            confidence_consecutive_passes: confidence.match_shape(&task.description, complexity),
            stage_enabled: ctx.review_stage_enabled(),
            last_fix_task,
            // SPEC section 10: a review covering the group's deferred tasks is
            // never skipped as simple or by learned confidence.
            covers_deferred: !covered.is_empty(),
        };
        if let Some(reason) = skip_review(&inputs) {
            tracing::info!("review skipped for {}: {}", task.id, reason.reason());
            ctx.notice(
                NoticeLevel::Info,
                format!("Review skipped for {}: {}.", task.id, reason.reason()),
            );
            // A skip other than the group deferral validated the task, so
            // the caller closes the group's record for the group's last
            // task; the deferral leaves it open for the group's real last
            // task.
            return ReviewOutcome::Skipped { deferred };
        }

        // The claims prerequisite gate: a warning only, applied to the
        // claims text the build step returned -- a missing or too-short
        // section falls back to the plan and the changed-file list.
        let claims = match claims {
            Some(text) if text.len() >= CLAIMS_MIN_BYTES => Some(text),
            Some(_) => {
                ctx.notice(
                    NoticeLevel::Warning,
                    format!(
                        "the build claims for {} are under {CLAIMS_MIN_BYTES} bytes; the reviewer falls back to the plan and the changed files",
                        task.id
                    ),
                );
                None
            }
            None => {
                ctx.notice(
                    NoticeLevel::Warning,
                    format!(
                        "no build claims found for {}; the reviewer falls back to the plan and the changed files",
                        task.id
                    ),
                );
                None
            }
        };

        // The changed files: from the working tree,
        // and against the groupwise group's base (passed in by the caller) so
        // the group's last review spans every commit of the group. No files
        // changed fails the review.
        let git = ctx.git();
        let changed = git.changed_files(group_base).await;
        if changed.is_empty() {
            ctx.notice(
                NoticeLevel::Error,
                format!("{}: no changed files to review", task.id),
            );
            return ReviewOutcome::Failed;
        }
        // The reviewer receives the diff when it is non-empty and at most
        // 50 KB, otherwise the changed-file list.
        let diff = git.diff(group_base).await;
        let diff = (!diff.trim().is_empty() && diff.len() <= DIFF_LIMIT_BYTES).then_some(diff);

        // The review material every non-per-file reviewer receives (SPEC
        // section 10): the gated claims, the raw plan and, when this review
        // covers other tasks of the group, the group scope with every covered
        // task's claims and every plan they were built from.
        let material = ReviewMaterial {
            claims: claims.map(str::to_string),
            plan: plan.map(str::to_string),
            group_plan,
            group: match &open_group {
                Some(record) if !covered.is_empty() => Some(review_scope::group_scope(
                    record, &covered, task, claims, plan,
                )),
                _ => None,
            },
        };

        // Generated files (snapshots, lockfiles) are no unit for a per-file
        // pass: they neither trigger multipass nor get a reviewer of their own,
        // so a snapshot-heavy change does not run dozens of per-file sessions.
        let reviewable: Vec<String> = changed
            .iter()
            .filter(|file| !is_generated(file))
            .cloned()
            .collect();

        // Check if we have multiple reviewers configured
        let members = ctx.members(AgentRole::Reviewer);
        let run = if let Some(ref members) = members {
            // Multi-agent review with orchestrator
            if members.len() < 2 {
                // Only one member, run as single agent
                let reviewer_params = Reviewer::new(
                    members[0].provider.clone(),
                    members[0].model.clone(),
                    None,
                    None,
                    None,
                );
                let mut reviewer = reviewer_params;
                if needs_multipass(ctx, &reviewable) {
                    match multipass_review(
                        ctx,
                        task,
                        &material,
                        &reviewable,
                        &changed,
                        &mut reviewer,
                    )
                    .await
                    {
                        Ok((outcome, record)) => ReviewRun::Outcome(outcome, Box::new(record)),
                        Err(ReviewExit::Cancelled) => ReviewRun::Cancelled,
                        Err(ReviewExit::Failed) => ReviewRun::Failed,
                    }
                } else {
                    let agent = ReviewerAgent::combined(
                        task,
                        &material,
                        &changed,
                        diff.as_deref(),
                        1,
                        (
                            ctx.settings().review_task_severity,
                            ctx.settings().confidence_threshold,
                        ),
                    );
                    match one_review(ctx, task, &agent, &mut reviewer).await {
                        Ok((outcome, record)) => ReviewRun::Outcome(outcome, Box::new(record)),
                        Err(ReviewExit::Cancelled) => ReviewRun::Cancelled,
                        Err(ReviewExit::Failed) => ReviewRun::Failed,
                    }
                }
            } else {
                // Run all members in parallel
                let sequence = AtomicU32::new(ctx.next_sequence_number());
                // T12.1: the prompt each member is first sent, announced with
                // its started line.
                let announced_prompt = first_review_prompt(
                    ctx,
                    task,
                    &material,
                    &reviewable,
                    &changed,
                    diff.as_deref(),
                );
                let start_instants =
                    announce_members(ctx, AgentRole::Reviewer, members, &announced_prompt).await;
                // T29.3: the reviewer members are announced, so the main
                // stream gets one waiting line with the member count.
                ctx.awaiting_members(members.len() as u32);

                let mut futures = Vec::new();
                for (i, member) in members.iter().enumerate() {
                    let task = task.clone();
                    let material = &material;
                    let changed = changed.clone();
                    let diff = diff.clone();
                    let review_dir = review_dir.to_path_buf();
                    let sequence = &sequence;
                    let announced_prompt = announced_prompt.clone();
                    let announced = start_instants.get(i).copied().unwrap_or_else(|| {
                        ctx.announce_agent(
                            AgentRole::Reviewer,
                            member.provider.slug(),
                            member.model.as_deref(),
                            &announced_prompt,
                            Some(AgentSlot::Agent(member.index)),
                        )
                    });

                    let future = async move {
                        let result = review_member(
                            ctx,
                            &task,
                            member,
                            material,
                            &changed,
                            diff.as_deref(),
                            &review_dir,
                            announced,
                            sequence,
                        )
                        .await;
                        // T29.1: report the member's outcome after its last
                        // pass, so the shell can tell this fan-out's end from
                        // a multipass reviewer's next pass. A missing report
                        // counts as failed; a cancel between passes as
                        // cancelled.
                        let outcome = match &result {
                            MemberResult::Proposal(_) => SessionOutcome::Finished,
                            MemberResult::Failed => SessionOutcome::Failed,
                            MemberResult::Cancelled => SessionOutcome::Cancelled,
                        };
                        ctx.member_finished(member.index, outcome);
                        result
                    };
                    futures.push(future);
                }

                let results = join_all(futures).await;
                let collected = collect(
                    results
                        .into_iter()
                        .enumerate()
                        .map(|(i, r)| (members[i].index, r))
                        .collect(),
                );

                match collected {
                    Proposals::Cancelled => {
                        ctx.notice(NoticeLevel::Warning, "Review cancelled; nothing committed.");
                        return ReviewOutcome::Cancelled;
                    }
                    Proposals::AllFailed => {
                        return ReviewOutcome::Failed;
                    }
                    Proposals::Ready(proposals) => {
                        // Run the orchestrator with member 1 (index 0)
                        let orch_provider = members[0].provider.clone();
                        let orch_model = members[0].model.clone();
                        let orch_slot = AgentSlot::Orchestrator;

                        // Create the orchestrator agent with proposals
                        let agent = ReviewerAgent::combined(
                            task,
                            &material,
                            &changed,
                            diff.as_deref(),
                            1,
                            (
                                ctx.settings().review_task_severity,
                                ctx.settings().confidence_threshold,
                            ),
                        )
                        .with_proposals(&proposals);

                        let start = ctx.announce_agent(
                            AgentRole::Reviewer,
                            orch_provider.slug(),
                            orch_model.as_deref(),
                            &agent.user_prompt(),
                            Some(orch_slot),
                        );

                        let mut orch_reviewer = Reviewer::new(
                            orch_provider,
                            orch_model,
                            Some(orch_slot),
                            Some(&sequence),
                            Some(start),
                        );

                        match one_review(ctx, task, &agent, &mut orch_reviewer).await {
                            Ok((outcome, record)) => {
                                // Only the orchestrator's report counts (SPEC section 6)
                                ReviewRun::Outcome(outcome, Box::new(record))
                            }
                            Err(ReviewExit::Cancelled) => {
                                ctx.notice(
                                    NoticeLevel::Warning,
                                    "Review cancelled; nothing committed.",
                                );
                                ReviewRun::Cancelled
                            }
                            Err(ReviewExit::Failed) => {
                                // Orchestrator failed or reported nothing
                                ReviewRun::Failed
                            }
                        }
                    }
                }
            }
        } else {
            // Single agent review (original path)
            let reviewer_params =
                Reviewer::new(ctx.reviewer().0, ctx.reviewer().1, None, None, None);
            let mut reviewer = reviewer_params;
            if needs_multipass(ctx, &reviewable) {
                match multipass_review(ctx, task, &material, &reviewable, &changed, &mut reviewer)
                    .await
                {
                    Ok((outcome, record)) => ReviewRun::Outcome(outcome, Box::new(record)),
                    Err(ReviewExit::Cancelled) => ReviewRun::Cancelled,
                    Err(ReviewExit::Failed) => ReviewRun::Failed,
                }
            } else {
                let agent = ReviewerAgent::combined(
                    task,
                    &material,
                    &changed,
                    diff.as_deref(),
                    1,
                    (
                        ctx.settings().review_task_severity,
                        ctx.settings().confidence_threshold,
                    ),
                );
                match one_review(ctx, task, &agent, &mut reviewer).await {
                    Ok((outcome, record)) => ReviewRun::Outcome(outcome, Box::new(record)),
                    Err(ReviewExit::Cancelled) => ReviewRun::Cancelled,
                    Err(ReviewExit::Failed) => ReviewRun::Failed,
                }
            }
        };
        // The verdict.
        let (report, verdict, final_record) = match run {
            ReviewRun::Cancelled => {
                ctx.notice(NoticeLevel::Warning, "Review cancelled; nothing committed.");
                return ReviewOutcome::Cancelled;
            }
            ReviewRun::Outcome(outcome, record) => (outcome.report, outcome.verdict, Some(*record)),
            ReviewRun::Failed => {
                // The reviewer agent must succeed: a failed session counts as
                // a missing report (one HIGH finding).
                tracing::error!("the reviewer session failed for {}", task.id);
                (
                    String::new(),
                    compute_verdict(
                        None,
                        ctx.settings().review_task_severity,
                        ctx.settings().confidence_threshold,
                    ),
                    None,
                )
            }
        };
        for below in &verdict.unqualified {
            tracing::warn!(
                "recorded {} finding for {} (confidence {:.2}): {}",
                below.severity,
                task.id,
                below.finding.confidence,
                below.finding.issue
            );
        }
        let review_path = write_review_file(ctx, review_dir, &task.id, &report);
        // The pass/fail outcome is recorded in the persistent learned-confidence
        // store in the background.
        record_review_outcome(ctx, task, complexity, verdict.passed);

        let step_outcome = if verdict.passed {
            ctx.notice(NoticeLevel::Info, format!("Review passed for {}.", task.id));
            // The group's last task completed its review validated: the
            // caller closes the record. A failed review keeps it so the
            // rerun still diffs the whole group.
            ReviewOutcome::Passed { deferred }
        } else if !verdict.report_missing && self.add_fix_tasks(task, &verdict).await {
            ReviewOutcome::TasksAdded
        } else {
            let report = review_path
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "the review report".into());
            ctx.notice(
                NoticeLevel::Error,
                format!(
                    "review failed for {}: qualifying findings remain, check report at {}",
                    task.id, report
                ),
            );
            ReviewOutcome::Failed
        };

        // Write the final result JSON for the review step with the ReviewOutcome.
        if let Some(record) = final_record {
            let failure = matches!(step_outcome, ReviewOutcome::Failed)
                .then(|| "qualifying findings remain".to_string());
            #[derive(Serialize)]
            struct ReviewResult<'a> {
                outcome: &'a crate::step::review::ReviewOutcome,
                verdict: &'a Verdict,
            }
            let review_result = ReviewResult {
                outcome: &step_outcome,
                verdict: &verdict,
            };
            // Update the record with the correct failure and write it
            let record = ResultRecord {
                path: record.path,
                agent: record.agent,
                provider: record.provider,
                model: record.model,
                exit_kind: record.exit_kind,
                success: record.success,
                failure,
            };
            record.write(&review_result);
        }

        step_outcome
    }

    /// Turns the verdict's qualifying findings into R tasks in the task's group.
    /// `false` means the review fails: the fix rounds are used up, or the tasks
    /// could not be written.
    async fn add_fix_tasks(&self, task: &Task, verdict: &Verdict) -> bool {
        let ctx = self.ctx;
        let Some(number) = task.group_number() else {
            return false;
        };
        // The reviewed task is still pending here but must not count as covering
        // a finding: a problem that survived an R task would otherwise be dropped.
        let pending: Vec<String> = ctx
            .pending_tasks()
            .into_iter()
            .filter(|t| t.id != task.id && t.group_number().as_ref() == Some(&number))
            .map(|t| t.description)
            .collect();
        let mut descriptions: Vec<String> = Vec::new();
        for found in &verdict.qualifying {
            let description = fix_description(found);
            if !pending.contains(&description) && !descriptions.contains(&description) {
                descriptions.push(description);
            }
        }
        if descriptions.is_empty() {
            // Pending R tasks already cover every finding: no round is used.
            return true;
        }
        let error = |text: String| {
            ctx.notice(NoticeLevel::Error, text);
            false
        };
        let tasks = match crate::task_list::file::load(ctx.task_file()) {
            Ok(tasks) => tasks,
            Err(e) => return error(format!("cannot read the task file: {e}")),
        };
        let path = ctx.group_fix_path(&number);
        let mut record = GroupFixRecord::load(&path)
            .and_then(|record| record.live(&tasks))
            .unwrap_or_default();
        let round = record.next_round(ctx.settings().groupwise_review, &task.description_hash());
        if u64::from(round) > ctx.settings().review_fix_rounds {
            return false;
        }
        record
            .tasks
            .extend(descriptions.iter().flat_map(|description| {
                patok_core::task::parse(&format!("- [ ] R{number}.1: {description}"))
                    .into_iter()
                    .map(move |added| (added.description_hash(), round))
            }));
        // The round is recorded before the tasks exist, so a failure between the
        // two can only cost a round, never add an unbounded one.
        if let Err(e) = record.save(&path) {
            return error(format!("cannot write {}: {e}", path.display()));
        }
        match ctx.add_fix_tasks(task, &descriptions).await {
            Ok(ids) => {
                ctx.reconcile();
                ctx.notice(
                    NoticeLevel::Info,
                    format!("Review of {} added {}.", task.id, ids.join(", ")),
                );
                true
            }
            Err(e) => error(format!("cannot add fix tasks: {e}")),
        }
    }
}

/// Writes the review report to the specified directory as
/// `<task id>-review-<timestamp>.md`, returning
/// its path for the failure notice.
fn write_review_file(
    ctx: &SessionContext,
    dir: &std::path::Path,
    task_id: &str,
    report: &str,
) -> Option<std::path::PathBuf> {
    match artifact::write_artifact(dir, &format!("{task_id}-review"), report) {
        Ok(path) => {
            ctx.notice(
                NoticeLevel::Info,
                format!("Review report written to {}", path.display()),
            );
            Some(path)
        }
        Err(e) => {
            ctx.notice(
                NoticeLevel::Warning,
                format!("cannot write {}: {}", e.path.display(), e.error),
            );
            None
        }
    }
}

/// Records one review outcome in the persistent learned-confidence store
/// in the background, for the
/// simple and medium shapes the feature matches on.
fn record_review_outcome(ctx: &SessionContext, task: &Task, complexity: Complexity, passed: bool) {
    if complexity == Complexity::Complex {
        return;
    }
    let description = task.description.clone();
    let path = ctx.review_confidence_path().to_path_buf();
    let date = artifact::unix_now().as_secs().to_string();
    tokio::spawn(async move {
        let mut confidence = ReviewConfidence::load(&path);
        confidence.record(&description, complexity, passed, &date);
        if let Err(error) = confidence.save(&path) {
            tracing::warn!(
                "cannot write the review confidence store {}: {error}",
                path.display()
            );
        }
    });
}

/// Run a review for one member agent.
/// Returns the MemberResult with the member's proposal or failure status.
#[allow(clippy::too_many_arguments)]
async fn review_member(
    ctx: &SessionContext,
    task: &Task,
    member: &Member,
    material: &ReviewMaterial,
    changed: &[String],
    diff: Option<&str>,
    review_dir: &std::path::Path,
    announced: Instant,
    sequence: &AtomicU32,
) -> MemberResult {
    let slot = AgentSlot::Agent(member.index);

    // Build the reviewer parameters
    let mut reviewer = Reviewer::new(
        member.provider.clone(),
        member.model.clone(),
        Some(slot),
        Some(sequence),
        Some(announced),
    );

    // Check the threshold for multipass
    let reviewable: Vec<String> = changed
        .iter()
        .filter(|file| !is_generated(file))
        .cloned()
        .collect();

    if needs_multipass(ctx, &reviewable) {
        match multipass_review(ctx, task, material, &reviewable, changed, &mut reviewer).await {
            Ok((outcome, record)) => {
                // Write the member's review file with suffix
                if !outcome.verdict.report_missing {
                    let write_result = artifact::write_artifact_with_suffix(
                        review_dir,
                        &format!("{}-review", task.id),
                        &outcome.report,
                        Some(member.index),
                    );
                    if write_result.is_err() {
                        ctx.notice(
                            NoticeLevel::Warning,
                            format!("cannot write review file for member {}", member.index),
                        );
                    }
                }
                // Record the result
                record.write(&outcome);

                if outcome.verdict.report_missing {
                    MemberResult::Failed
                } else {
                    MemberResult::Proposal(outcome.report)
                }
            }
            Err(ReviewExit::Cancelled) => MemberResult::Cancelled,
            Err(ReviewExit::Failed) => MemberResult::Failed,
        }
    } else {
        // Single pass review
        let agent = ReviewerAgent::combined(
            task,
            material,
            changed,
            diff,
            1,
            (
                ctx.settings().review_task_severity,
                ctx.settings().confidence_threshold,
            ),
        );
        match one_review(ctx, task, &agent, &mut reviewer).await {
            Ok((outcome, record)) => {
                // Write the member's review file with suffix
                if !outcome.verdict.report_missing {
                    let write_result = artifact::write_artifact_with_suffix(
                        review_dir,
                        &format!("{}-review", task.id),
                        &outcome.report,
                        Some(member.index),
                    );
                    if write_result.is_err() {
                        ctx.notice(
                            NoticeLevel::Warning,
                            format!("cannot write review file for member {}", member.index),
                        );
                    }
                }
                // Record the result
                record.write(&outcome);

                if outcome.verdict.report_missing {
                    MemberResult::Failed
                } else {
                    MemberResult::Proposal(outcome.report)
                }
            }
            Err(ReviewExit::Cancelled) => MemberResult::Cancelled,
            Err(ReviewExit::Failed) => MemberResult::Failed,
        }
    }
}

/// One reviewer session: announced as the active agent (T11.1), recorded
/// with the reviewer allowlist, its raw stream written to the history log,
/// and its captured final message validated by the agent (the combined and
/// integration reviewers compute the verdict over it, the per-file
/// reviewer parses its findings out of it).
async fn one_review<A: Agent>(
    ctx: &SessionContext,
    task: &Task,
    agent: &A,
    reviewer: &mut Reviewer<'_>,
) -> Result<(A::Session, ResultRecord), ReviewExit> {
    let role = agent.role();
    let slot = reviewer.slot;

    // Use announced instant if available, otherwise announce now
    let start = match reviewer.announced.take() {
        Some(instant) => StageStart::Announced(instant),
        None => StageStart::Announce,
    };

    // Get sequence number
    let seq = match reviewer.sequence {
        Some(counter) => counter.fetch_add(1, Ordering::Relaxed),
        None => ctx.next_sequence_number(),
    };

    // Set the slot in the agent prompt
    let mut prompt = AgentPrompt::of(agent);
    prompt.slot = slot;

    let (exit, record) = if let Some(_counter) = reviewer.sequence {
        // Use run_stage_inner to avoid double-counting
        run_stage_inner(
            ctx,
            &reviewer.provider,
            reviewer.model.as_deref(),
            start,
            role,
            prompt,
            StageWords {
                capture: true,
                could_not_start: format!(
                    "review agent {} for {}: could not start",
                    slot.map(slot_display).unwrap_or_default(),
                    task.id
                ),
                default_failure: "review failed".into(),
                cancelled_notice: None,
                failure_level: NoticeLevel::Warning,
                failure_prefix: format!(
                    "review agent {} for {}: ",
                    slot.map(slot_display).unwrap_or_default(),
                    task.id
                ),
                failure_suffix: "; skipping it".to_string(),
            },
            seq,
        )
        .await
    } else {
        run_stage(
            ctx,
            &reviewer.provider,
            reviewer.model.as_deref(),
            start,
            role,
            prompt,
            StageWords {
                capture: true,
                could_not_start: format!("reviewer could not start for {}", task.id),
                default_failure: "review failed".into(),
                cancelled_notice: None,
                failure_level: NoticeLevel::Error,
                failure_prefix: format!("review for {}: ", task.id),
                failure_suffix: String::new(),
            },
        )
        .await
    };

    match exit {
        StageExit::Completed(events) => match agent.validate(&events) {
            Ok(session_outcome) => Ok((session_outcome, record)),
            Err(reason) => {
                record
                    .failure(reason.to_string())
                    .write(&serde_json::Value::Null);
                Err(ReviewExit::Failed)
            }
        },
        StageExit::Cancelled => {
            record.write(&serde_json::Value::Null);
            Err(ReviewExit::Cancelled)
        }
        StageExit::Failed => {
            record.write(&serde_json::Value::Null);
            Err(ReviewExit::Failed)
        }
    }
}

/// The multipass review: one read-only reviewer
/// session per changed file (a failed file review is skipped, the loop
/// continues), then one integration reviewer session over the merged,
/// de-duplicated findings that produces the final report. The integration
/// session receives the same review material as a single reviewer (SPEC
/// section 10); the per-file sessions stay limited to their one file.
async fn multipass_review(
    ctx: &SessionContext,
    task: &Task,
    material: &ReviewMaterial,
    reviewable: &[String],
    changed: &[String],
    reviewer: &mut Reviewer<'_>,
) -> Result<(agents::ReviewOutcome, ResultRecord), ReviewExit> {
    // Check for cancellation before starting
    if ctx.cancel_token().is_cancelled() {
        return Err(ReviewExit::Cancelled);
    }

    let mut merged = Findings::default();
    for file in reviewable {
        // Check for cancellation before each pass
        if ctx.cancel_token().is_cancelled() {
            return Err(ReviewExit::Cancelled);
        }

        let agent = FileReviewerAgent::new(task, file, 1);
        match one_review(ctx, task, &agent, reviewer).await {
            Err(ReviewExit::Cancelled) => return Err(ReviewExit::Cancelled),
            Err(ReviewExit::Failed) => {
                // A failed file review is skipped and the loop continues.
                continue;
            }
            Ok((Some(findings), record)) => {
                merge_findings(&mut merged, findings.clone());
                // Write the per-file review record with its findings
                record.write(&findings);
            }
            Ok((None, record)) => {
                // Write the per-file review record with null outcome
                record.write(&serde_json::Value::Null);
            }
        }
    }
    let findings_json = serde_json::to_string_pretty(&merged).unwrap_or_default();
    let agent = ReviewerAgent::integration(
        task,
        material,
        &findings_json,
        changed,
        2,
        (
            ctx.settings().review_task_severity,
            ctx.settings().confidence_threshold,
        ),
    );
    let (mut outcome, record) = one_review(ctx, task, &agent, reviewer).await?;
    // The integration pass is told not to repeat the per-file findings, so the
    // verdict is taken over both, or they would never become tasks.
    if !outcome.verdict.report_missing {
        let mut all = merged;
        merge_findings(
            &mut all,
            parse_report(&outcome.report).findings.unwrap_or_default(),
        );
        outcome.verdict = verdict_over(
            &all,
            ctx.settings().review_task_severity,
            ctx.settings().confidence_threshold,
        );
    }
    outcome.report.push_str(&format!(
        "\n\n## Per-file findings\n\n```json\n{findings_json}\n```\n"
    ));
    Ok((outcome, record))
}
