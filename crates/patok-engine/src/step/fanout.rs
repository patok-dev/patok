//! Multi-agent execution support for research and plan steps.
//!
//! This module provides the fanout functionality for running multiple agent
//! members in parallel and collecting their outputs for orchestrator processing.

use std::sync::Arc;
use std::time::Instant;

use patok_core::event::{AgentRole, AgentSlot, EngineEvent, NoticeLevel};
use patok_providers::Provider;

use crate::context::{Pause, SessionContext};
use crate::step::agent_run::{AgentPrompt, ResultRecord, StageWords};

use super::agent_run::run_stage_inner;

/// The result of running multiple agent members in parallel.
#[derive(Debug)]
pub(crate) enum Proposals {
    /// All members were cancelled or the operation was cancelled.
    Cancelled,
    /// All members failed to produce valid output.
    AllFailed,
    /// At least one member succeeded; contains the (index, output) pairs in index order.
    Ready(Vec<(u32, String)>),
}

/// Runs all member agents in parallel for a research or plan step.
/// 
/// This function:
/// 1. Pauses for the agent pause (once for all members)
/// 2. Takes the base sequence number
/// 3. Announces all members first
/// 4. Runs them concurrently with join_all
/// 5. Collects their outputs and writes result records
/// 6. Returns the proposals for orchestrator processing
pub(crate) async fn run_members(
    ctx: &SessionContext,
    members: Vec<crate::context::Member>,
    role: AgentRole,
    base_prompt: &impl crate::agents::Agent,
    task_id: &str,
    subject: &str, // "research" | "plan"
    report_stem: &str,
) -> Proposals {
    use crate::agents::{captured_text, Agent};
    use crate::step::agent_run::StageStart;
    use futures::future::join_all;

    // Pause once for all members
    ctx.pause(Pause::Agent).await;

    // Take the base sequence number
    let base_seq = ctx.next_sequence_number();

    // Build the agent prompts for each member
    let member_count = members.len();
    let mut futures = Vec::with_capacity(member_count);
    let mut member_outputs = Vec::with_capacity(member_count);

    // Pre-announce all members first
    let mut start_instants = Vec::with_capacity(member_count);
    for member in &members {
        let slot = AgentSlot::Agent(member.index);
        let start = ctx.announce_agent(
            role,
            member.provider.slug(),
            member.model.as_deref(),
            Some(slot),
        );
        start_instants.push(start);
    }

    // Run all members concurrently
    for (i, member) in members.iter().enumerate() {
        let slot = AgentSlot::Agent(member.index);
        let seq = base_seq + i as u32;
        
        // Create the read-only prompt for this member
        let mut prompt = AgentPrompt::of(base_prompt);
        prompt.read_only = true;
        // Remove write tools for read-only members
        prompt.tools = &[patok_providers::Tool::Bash]; // This will be filtered - need to check what tools should be removed
        prompt.slot = Some(slot);
        
        let provider = member.provider.clone();
        let model = member.model.clone();
        let member_role = role;
        let member_seq = seq;
        let member_index = member.index;
        
        let future = async move {
            let words = StageWords {
                capture: true,
                could_not_start: format!("{subject} agent {} for {task_id}: ", member_index),
                default_failure: format!("{subject} failed"),
                cancelled_notice: None, // Individual member cancellation is handled by the overall cancellation
                failure_level: NoticeLevel::Warning,
                failure_prefix: format!("{subject} agent {} for {task_id}: ", member_index),
                failure_suffix: "; skipping it".to_string(),
            };

            // Use the inner run function
            let result = run_stage_inner(
                ctx,
                &provider,
                model.as_deref(),
                StageStart::Announced(start_instants[i]),
                member_role,
                prompt,
                words,
                member_seq,
            ).await;

            result
        };

        futures.push(future);
    }

    // Wait for all futures to complete
    let results = join_all(futures).await;

    // Process results and collect outputs
    let mut outputs = Vec::new();
    let mut any_rate_limited = false;
    let mut any_cancelled = false;
    let mut all_failed = true;

    for (i, (exit, record)) in results.into_iter().enumerate() {
        let member = &members[i];
        let seq = base_seq + i as u32;
        
        // Record the agent for rate limiting
        if let Some(ref result) = record.failure {
            if result.contains("rate limited") || result.contains("Rate limit") {
                any_rate_limited = true;
            }
        }

        match exit {
            super::agent_run::StageExit::Cancelled => {
                any_cancelled = true;
                record.write(&format!("Cancelled"));
            }
            super::agent_run::StageExit::Failed => {
                record.write(&format!("Failed"));
            }
            super::agent_run::StageExit::Completed(events) => {
                // Extract the text output
                let output = captured_text(&events);
                if output.trim().is_empty() {
                    // Empty output counts as failure
                    ctx.notice(
                        NoticeLevel::Warning,
                        format!("{subject} agent {} for {task_id}: empty output; skipping it", member.index),
                    );
                    record.failure("empty output").write(&format!("Failed"));
                } else {
                    // Write the suffixed report
                    write_member_report(ctx, report_stem, member.index, &output);
                    outputs.push((member.index, output));
                    all_failed = false;
                    record.write(&format!("Proposal"));
                }
            }
        }
    }

    // Record any rate limiting from members
    ctx.record_agent(any_rate_limited);

    // Check for cancellation
    if ctx.cancel_token().is_cancelled() || any_cancelled {
        return Proposals::Cancelled;
    }

    // Check if all failed
    if outputs.is_empty() {
        return Proposals::AllFailed;
    }

    // Sort outputs by index
    outputs.sort_by_key(|(index, _)| *index);
    Proposals::Ready(outputs)
}

/// Writes a member's report with the appropriate suffix.
fn write_member_report(ctx: &SessionContext, stem: &str, index: u32, report: &str) {
    let dir = ctx.current_task_dir();
    let prefix = if stem.ends_with("-research") || stem.ends_with("-plan") {
        stem.to_string()
    } else {
        format!("{stem}-research", stem = stem)
    };
    let path = crate::artifact::write_artifact_with_suffix(&dir, &prefix, report, Some(index));
    match path {
        Ok(path) => ctx.notice(
            NoticeLevel::Info,
            format!("Member {} report written to {}", index, path.display()),
        ),
        Err(e) => ctx.notice(
            NoticeLevel::Warning,
            format!("cannot write member {} report: {}", index, e.error),
        ),
    }
}
