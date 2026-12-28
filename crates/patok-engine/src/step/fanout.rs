//! Multi-agent execution support: member announcement and result collection.

use std::time::Instant;

use patok_core::event::{AgentRole, AgentSlot};

use crate::context::{Member, SessionContext};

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
/// Returns the start instants for each member in the same order.
pub(crate) async fn announce_members(
    ctx: &SessionContext,
    role: AgentRole,
    members: &[Member],
) -> Vec<Instant> {
    use crate::context::Pause;

    ctx.pause(Pause::Agent).await;

    members
        .iter()
        .map(|member| {
            let slot = AgentSlot::Agent(member.index);
            ctx.announce_agent(role, member.provider.slug(), member.model.as_deref(), Some(slot))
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
        let results = vec![
            (1, MemberResult::Cancelled),
            (2, MemberResult::Cancelled),
        ];
        assert_eq!(collect(results), Proposals::Cancelled);
    }

    #[test]
    fn collect_cancelled_and_failed_is_cancelled() {
        let results = vec![
            (1, MemberResult::Cancelled),
            (2, MemberResult::Failed),
        ];
        assert_eq!(collect(results), Proposals::Cancelled);
    }
}
