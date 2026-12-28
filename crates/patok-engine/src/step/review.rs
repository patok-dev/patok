//! The per-task review step: the skip rules, the reviewer sessions, the
//! verdict, the review file and the learned-confidence store.

use patok_core::complexity::{self, Complexity};
use patok_core::event::NoticeLevel;
use patok_core::task::Task;

use crate::agents::{
    self, Agent, FileReviewerAgent, Findings, ReviewConfidence, ReviewerAgent, SkipInputs, Verdict,
    compute_verdict, is_generated, merge_findings, skip_review,
};
use crate::artifact;
use crate::context::SessionContext;
use crate::pipeline::group::group_deferred;
use crate::step::agent_run::{
    AgentPrompt, ResultRecord, StageExit, StageStart, StageWords, run_stage,
};
use serde::Serialize;

/// The largest git diff the reviewer prompt carries:
/// 50 KB; a larger or empty diff falls back to the changed-file list.
const DIFF_LIMIT_BYTES: usize = 50 * 1024;

/// The build claims prerequisite gate: a claims text under
/// this many bytes warns and the reviewer falls back to the plan and files.
const CLAIMS_MIN_BYTES: usize = 10;

/// The outcome of one task's review step. A passed or skipped review
/// carries whether the task was group-deferred: the deferral is not the
/// group's last task, so the caller keeps the group's record open for its
/// real last task; only a passed or skipped review closes the group.
#[derive(Debug, Serialize)]
pub(crate) enum ReviewOutcome {
    /// The review passed: the task is validated.
    Passed { deferred: bool },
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
/// fresh-context reviewer sessions that review and fix in one pass, then
/// computes the verdict, writes the review file and records the
/// learned-confidence outcome. `plan` and `claims` are the prior plan and
/// build-claims artifacts the build flow hands it (`claims` comes from the
/// build step, not from disk, section 11), and `group_base` is the SHA the
/// groupwise-review group diffs across. The step sets no tiles and does not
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
        let inputs = SkipInputs {
            review_in_loop: ctx.settings().review_in_loop,
            group_deferred: ctx.settings().groupwise_review && deferred,
            skip_review_for_simple: ctx.settings().skip_review_for_simple,
            complexity: Some(complexity),
            builder_clean: true,
            review_confidence_threshold: ctx.settings().review_confidence_threshold,
            confidence_consecutive_passes: confidence.match_shape(&task.description, complexity),
            stage_enabled: ctx.review_stage_enabled(),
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

        // Applied fixes are inferred from per-file content hashes taken before
        // and after the reviewer, over the same changed-file set.
        let before = file_hashes(ctx, &changed);
        // Generated files (snapshots, lockfiles) are no unit for a per-file
        // pass: they neither trigger multipass nor get a reviewer of their own,
        // so a snapshot-heavy change does not run dozens of per-file sessions.
        let reviewable: Vec<String> = changed
            .iter()
            .filter(|file| !is_generated(file))
            .cloned()
            .collect();
        let run = if ctx.settings().review_multipass_threshold > 0
            && reviewable.len() as u64 > ctx.settings().review_multipass_threshold
        {
            match multipass_review(ctx, task, &reviewable, &changed).await {
                Ok((outcome, record)) => ReviewRun::Outcome(outcome, Box::new(record)),
                Err(ReviewExit::Cancelled) => ReviewRun::Cancelled,
                Err(ReviewExit::Failed) => ReviewRun::Failed,
            }
        } else {
            let agent = ReviewerAgent::combined(
                task,
                claims,
                plan,
                &changed,
                diff.as_deref(),
                1,
                ctx.settings().confidence_threshold,
            );
            match one_review(ctx, task, &agent).await {
                Ok((outcome, record)) => ReviewRun::Outcome(outcome, Box::new(record)),
                Err(ReviewExit::Cancelled) => ReviewRun::Cancelled,
                Err(ReviewExit::Failed) => ReviewRun::Failed,
            }
        };
        let after = file_hashes(ctx, &changed);
        let applied: Vec<String> = changed
            .iter()
            .zip(before.iter().zip(after.iter()))
            .filter(|(_, (was, now))| was != now)
            .map(|(file, _)| file.clone())
            .collect();
        if applied.is_empty() {
            tracing::info!("the reviewer applied no fixes for {}", task.id);
        } else {
            tracing::info!(
                "the reviewer applied fixes in {} for {}: {}",
                applied.len(),
                task.id,
                applied.join(", ")
            );
        }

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
                    compute_verdict(None, ctx.settings().confidence_threshold),
                    None,
                )
            }
        };
        for below in &verdict.below_threshold {
            tracing::warn!(
                "below-confidence {} finding for {} (confidence {:.2}): {}",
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
        } else {
            let report = review_path
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "the review report".into());
            ctx.notice(
                NoticeLevel::Error,
                format!(
                    "review failed for {}: HIGH/MEDIUM issues remain, check report at {}",
                    task.id, report
                ),
            );
            ReviewOutcome::Failed
        };

        // Write the final result JSON for the review step with the ReviewOutcome.
        if let Some(record) = final_record {
            let failure = if verdict.passed {
                None
            } else {
                Some("HIGH/MEDIUM issues remain".to_string())
            };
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
}

/// The SHA-256 content hashes of `files` (missing files hash to none):
/// taken before and after the reviewer, they infer the applied fixes.
fn file_hashes(ctx: &SessionContext, files: &[String]) -> Vec<Option<String>> {
    use sha2::{Digest, Sha256};
    files
        .iter()
        .map(|file| {
            std::fs::read(ctx.project_dir().join(file))
                .ok()
                .map(|bytes| format!("{:x}", Sha256::digest(&bytes)))
        })
        .collect()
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

/// One reviewer session: announced as the active agent (T11.1), recorded
/// with the reviewer allowlist, its raw stream written to the history log,
/// and its captured final message validated by the agent (the combined and
/// integration reviewers compute the verdict over it, the per-file
/// reviewer parses its findings out of it).
async fn one_review<A: Agent>(
    ctx: &SessionContext,
    task: &Task,
    agent: &A,
) -> Result<(A::Session, ResultRecord), ReviewExit> {
    // The starting line names the provider the review actually runs on
    // (vibe when the reviewer provider is vibe), so the reviewer
    // pair resolves first (T78.1).
    let (provider, model) = ctx.reviewer();
    let (exit, record) = run_stage(
        ctx,
        &provider,
        model.as_deref(),
        StageStart::Announce,
        agent.role(),
        AgentPrompt::of(agent),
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
    .await;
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

/// The multipass review: one report-only reviewer
/// session per changed file (a failed file review is skipped, the loop
/// continues), then one integration reviewer session over the merged,
/// de-duplicated findings that produces the final report.
async fn multipass_review(
    ctx: &SessionContext,
    task: &Task,
    reviewable: &[String],
    changed: &[String],
) -> Result<(agents::ReviewOutcome, ResultRecord), ReviewExit> {
    let mut merged = Findings::default();
    for file in reviewable {
        let agent = FileReviewerAgent::new(task, file, 1);
        match one_review(ctx, task, &agent).await {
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
        &findings_json,
        changed,
        2,
        ctx.settings().confidence_threshold,
    );
    one_review(ctx, task, &agent).await
}
