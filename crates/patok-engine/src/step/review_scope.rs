//! The group review's scope gathering (SPEC section 10): which tasks a group
//! review covers besides the current one, each covered task's build claims
//! and every plan the covered tasks were built from. The review step hands
//! the resulting [`GroupScope`] to every non-per-file reviewer.

use patok_core::task::Task;

use crate::agents::{CoveredPlan, CoveredTask, GroupScope};
use crate::artifact;
use crate::pipeline::group::OpenGroup;
use crate::step::review::CLAIMS_MIN_BYTES;

/// The tasks of the open group `record` covers besides `current`, matched
/// against the task file by description hash: preferring the same ID,
/// otherwise a task of the same group number, because IDs can be renumbered.
/// Members no longer in the task file are skipped with a warning. The result
/// is in record order, deduplicated by task ID, as (ID at build time, task);
/// the caller adds `current` last.
pub(crate) fn covered_tasks(
    record: &OpenGroup,
    file_tasks: &[Task],
    current: &Task,
) -> Vec<(String, Task)> {
    let mut covered: Vec<(String, Task)> = Vec::new();
    for (id, hash) in &record.members {
        if id == &current.id {
            continue;
        }
        let found = file_tasks
            .iter()
            .find(|task| &task.id == id && &task.description_hash() == hash)
            .or_else(|| {
                file_tasks.iter().find(|task| {
                    &task.description_hash() == hash
                        && task.group_number() == current.group_number()
                })
            });
        match found {
            Some(task) => {
                if !covered.iter().any(|(_, seen)| seen.id == task.id) {
                    covered.push((id.clone(), task.clone()));
                }
            }
            None => {
                tracing::warn!(
                    "open-group member {id} is no longer in the task file; the group review skips it"
                );
            }
        }
    }
    covered
}

/// The group scope a review of `current` covers: every covered task with its
/// build claims and every plan the tasks were built from (SPEC section 10).
///
/// Claims come from the newest `<built id>-claims` artifact across the
/// group's task dirs, text shorter than [`CLAIMS_MIN_BYTES`] counting as
/// missing; the current task uses the gated in-memory claims and is added
/// last. Plans are the `group-<N>-plan` and `<built id>-plan` artifacts
/// across the task dirs, sorted by timestamp, with the current plan appended
/// last when its text is not already there -- which catches a reused group
/// plan whose file sits outside the task dirs -- deduplicated by trimmed
/// text, so a redone plan keeps both entries.
pub(crate) fn group_scope(
    record: &OpenGroup,
    covered: &[(String, Task)],
    current: &Task,
    current_claims: Option<&str>,
    current_plan: Option<&str>,
) -> GroupScope {
    let mut tasks: Vec<CoveredTask> = covered
        .iter()
        .map(|(built_id, task)| CoveredTask {
            id: task.id.clone(),
            description: task.description.clone(),
            claims: newest_claims(record, built_id),
        })
        .collect();
    tasks.push(CoveredTask {
        id: current.id.clone(),
        description: current.description.clone(),
        claims: current_claims.map(str::to_string),
    });

    // Every plan prefix to collect: the group plan and each covered task's
    // own plan, by the ID the artifacts were named with at build time.
    let mut prefixes: Vec<String> = vec![format!("group-{}-plan", record.number)];
    prefixes.extend(
        covered
            .iter()
            .map(|(built_id, _)| format!("{built_id}-plan")),
    );
    prefixes.push(format!("{}-plan", current.id));

    let mut found: Vec<(u64, String, String)> = Vec::new();
    for dir in &record.task_dirs {
        for prefix in &prefixes {
            for (timestamp, path) in artifact::timestamped_artifacts(dir, prefix) {
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let label = path
                    .file_name()
                    .map(|name| name.to_string_lossy().trim_end_matches(".md").to_string())
                    .unwrap_or_else(|| prefix.clone());
                found.push((timestamp, label, text));
            }
        }
    }
    found.sort_by_key(|(timestamp, _, _)| *timestamp);
    let mut plans: Vec<CoveredPlan> = Vec::new();
    for (_, label, text) in found {
        if !plans.iter().any(|plan| plan.text.trim() == text.trim()) {
            plans.push(CoveredPlan { label, text });
        }
    }
    if let Some(text) = current_plan
        && !plans.iter().any(|plan| plan.text.trim() == text.trim())
    {
        plans.push(CoveredPlan {
            label: format!("{}-plan (this build)", current.id),
            text: text.to_string(),
        });
    }

    GroupScope { tasks, plans }
}

/// The newest `<built id>-claims` artifact across the group's task dirs;
/// text shorter than [`CLAIMS_MIN_BYTES`] counts as missing.
fn newest_claims(record: &OpenGroup, built_id: &str) -> Option<String> {
    let prefix = format!("{built_id}-claims");
    let mut newest: Option<(u64, String)> = None;
    for dir in &record.task_dirs {
        for (timestamp, path) in artifact::timestamped_artifacts(dir, &prefix) {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if newest.as_ref().is_none_or(|(best, _)| timestamp > *best) {
                newest = Some((timestamp, text));
            }
        }
    }
    newest.and_then(|(_, text)| (text.len() >= CLAIMS_MIN_BYTES).then_some(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use patok_core::task::parse;
    use std::path::Path;

    fn task(line: &str) -> Task {
        parse(line)[0].clone()
    }

    fn record(dirs: &[&Path]) -> OpenGroup {
        OpenGroup {
            number: "1".into(),
            base: "base".into(),
            last: "last".into(),
            members: Vec::new(),
            task_dirs: dirs.iter().map(|dir| dir.to_path_buf()).collect(),
        }
    }

    #[test]
    fn claims_across_two_dirs_newest_wins() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        std::fs::write(dir_a.path().join("T1.1-claims-100.md"), "old claims text").unwrap();
        std::fs::write(dir_b.path().join("T1.1-claims-200.md"), "new claims text").unwrap();
        let record = record(&[dir_a.path(), dir_b.path()]);
        let covered = vec![("T1.1".to_string(), task("- [ ] T1.1: first\n"))];
        let current = task("- [ ] T1.2: second\n");
        let scope = group_scope(&record, &covered, &current, Some("current claims"), None);
        // The newest artifact across the dirs wins.
        assert_eq!(scope.tasks[0].claims.as_deref(), Some("new claims text"));
        // The current task uses the gated in-memory claims and is added last.
        assert_eq!(scope.tasks[1].id, "T1.2");
        assert_eq!(scope.tasks[1].claims.as_deref(), Some("current claims"));
    }

    #[test]
    fn a_short_or_absent_claim_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        // Under CLAIMS_MIN_BYTES counts as missing.
        std::fs::write(dir.path().join("T1.1-claims-100.md"), "short").unwrap();
        let record = record(&[dir.path()]);
        let current = task("- [ ] T1.2: second\n");
        let covered = vec![("T1.1".to_string(), task("- [ ] T1.1: first\n"))];
        let scope = group_scope(&record, &covered, &current, None, None);
        assert_eq!(scope.tasks[0].claims, None);
        // No artifact at all is missing too.
        let covered = vec![("T1.9".to_string(), task("- [ ] T1.9: ninth\n"))];
        let scope = group_scope(&record, &covered, &current, None, None);
        assert_eq!(scope.tasks[0].claims, None);
    }

    #[test]
    fn a_renumbered_member_is_found_by_description_hash() {
        let dir = tempfile::tempdir().unwrap();
        let first = task("- [ ] T1.1: add the first file\n");
        let mut record = record(&[dir.path()]);
        // The member was committed as T1.1; the file renumbered it to T1.5.
        record.members = vec![("T1.1".into(), first.description_hash())];
        let file_tasks = vec![
            task("- [ ] T1.5: add the first file\n"),
            task("- [ ] T1.2: other\n"),
        ];
        let current = task("- [ ] T1.2: other\n");
        let covered = covered_tasks(&record, &file_tasks, &current);
        assert_eq!(covered.len(), 1);
        // The ID at build time keys the artifacts; the task is the file's.
        assert_eq!(covered[0].0, "T1.1");
        assert_eq!(covered[0].1.id, "T1.5");
        // The current task is never covered, and a member gone from the file
        // is skipped.
        record.members = vec![
            ("T1.2".into(), current.description_hash()),
            ("T1.9".into(), "0".repeat(64)),
        ];
        assert!(covered_tasks(&record, &file_tasks, &current).is_empty());
    }

    #[test]
    fn a_redone_group_plan_gives_two_entries_and_a_suffixed_proposal_plan_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("group-1-plan-100.md"), "plan version one").unwrap();
        std::fs::write(dir.path().join("group-1-plan-200.md"), "plan version two").unwrap();
        // A member proposal plan with the -N suffix is not a plan artifact.
        std::fs::write(dir.path().join("group-1-plan-300-2.md"), "member proposal").unwrap();
        // A per-task plan of a covered task is collected too.
        std::fs::write(dir.path().join("T1.1-plan-150.md"), "task plan").unwrap();
        let record = record(&[dir.path()]);
        let covered = vec![("T1.1".to_string(), task("- [ ] T1.1: first\n"))];
        let current = task("- [ ] T1.2: second\n");
        // Sorted by timestamp; the current plan duplicates the newest disk
        // plan's text, so it is not appended again.
        let scope = group_scope(&record, &covered, &current, None, Some("plan version two"));
        let texts: Vec<&str> = scope.plans.iter().map(|plan| plan.text.as_str()).collect();
        assert_eq!(texts, ["plan version one", "task plan", "plan version two"]);
        assert_eq!(scope.plans[0].label, "group-1-plan-100");
        assert!(!texts.contains(&"member proposal"));
        // A current plan whose text is not on disk (a reused group plan whose
        // file sits outside the task dirs) is appended last.
        let scope = group_scope(&record, &covered, &current, None, Some("a reused plan"));
        let texts: Vec<&str> = scope.plans.iter().map(|plan| plan.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "plan version one",
                "task plan",
                "plan version two",
                "a reused plan"
            ]
        );
        assert_eq!(scope.plans[3].label, "T1.2-plan (this build)");
    }
}
