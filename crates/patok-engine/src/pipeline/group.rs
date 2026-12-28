//! The groupwise-review group tracking: the group deferral, the five-position
//! progress indicator and the persistent open-group record with its resume
//! decision. The groupwise research record (one saved research report per group)
//! lives here too. Everything here is deterministic and unit-tested; the group
//! wiring in `BuildPipeline` calls into it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use patok_core::task::{Task, group_number_of};

/// Whether a pending task after the current one shares its leading number, so
/// groupwise review defers the current task's review to the group's last task. The
/// current task's own ID never counts.
pub(crate) fn group_deferred(current: &str, pending_after: &[String]) -> bool {
    let Some(number) = group_number_of(current) else {
        return false;
    };
    pending_after
        .iter()
        .any(|id| id != current && group_number_of(id).as_deref() == Some(number.as_str()))
}

/// The five-position progress indicator written into the task line: Research, Plan, a
/// plan-self-review sub-slot, Build, Review -- each the stage letters when it
/// ran or `-` when skipped, the sub-slot `.` in this build -- followed by `!`
/// when the task was not validated.
pub(crate) fn progress(
    ran_research: bool,
    ran_plan: bool,
    ran_build: bool,
    ran_review: bool,
    validated: bool,
) -> String {
    let mut token = String::from("[");
    token.push(if ran_research { 'R' } else { '-' });
    token.push(if ran_plan { 'P' } else { '-' });
    token.push('.');
    token.push(if ran_build { 'B' } else { '-' });
    token.push(if ran_review { 'R' } else { '-' });
    if !validated {
        token.push('!');
    }
    token.push(']');
    token
}

/// The groupwise-review group currently open across restarts: the shared leading
/// task-ID number, the group's base and last full commit SHAs, the
/// (task ID, description hash) of every task committed into the group, and
/// the task directory path of every task run that joined the group.
/// Stored as `open-group.json` in the data dir; a missing or corrupt file
/// means no open group.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct OpenGroup {
    /// The group's leading task-ID number (`"1"` for `T1.2`).
    pub number: String,
    /// The full SHA of the commit the group started at.
    pub base: String,
    /// The full SHA of the group's last commit.
    pub last: String,
    /// `(task_id, description_hash)` per task committed into the group.
    pub members: Vec<(String, String)>,
    /// Task directory path of every task run that joined the group, in run order.
    /// A retry adds its new dir, so the list can name the same task ID twice.
    #[serde(default)]
    pub task_dirs: Vec<PathBuf>,
}

impl OpenGroup {
    /// Loads the open group from `path`; a missing or corrupt file is no
    /// open group.
    pub(crate) fn load(path: &Path) -> Option<Self> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
    }

    /// Saves the open group to `path`, best-effort: the error is returned
    /// for the caller to log.
    pub(crate) fn save(&self, path: &Path) -> std::io::Result<()> {
        patok_core::utils::atomic_write::write_atomic(
            path,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    /// Clears the open-group record by deleting its file; a missing file is
    /// already clear.
    pub(crate) fn clear(path: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Returns the task directory of the last task that joined the group.
    pub(crate) fn last_task_dir(&self) -> Option<&Path> {
        self.task_dirs.last().map(|p| p.as_path())
    }
}

/// The groupwise saved record: the text (research report or plan) and the
/// (task ID, description hash) pairs it covers. Stored as
/// `<data_dir>/group-research-<number>.json` or `<data_dir>/group-plan-<number>.json`;
/// a missing or corrupt file gives `None`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedGroupRecord {
    /// `(task_id, description_hash)` of every task this record covers.
    pub covered: Vec<(String, String)>,
    /// The record text (research report or plan).
    #[serde(alias = "report")]
    pub text: String,
}

impl SavedGroupRecord {
    /// Loads the saved group record from `path`; a missing or corrupt file
    /// returns `None`.
    pub(crate) fn load(path: &Path) -> Option<Self> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
    }

    /// Saves the record to `path` atomically.
    pub(crate) fn save(&self, path: &Path) -> std::io::Result<()> {
        patok_core::utils::atomic_write::write_atomic(
            path,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    /// Whether this saved record covers the given task (both ID and
    /// description hash match).
    pub(crate) fn covers(&self, task: &Task) -> bool {
        self.covered
            .iter()
            .any(|(id, hash)| id == &task.id && hash == &task.description_hash())
    }

    /// Clears the saved group record by deleting its file; a missing file is
    /// already clear.
    pub(crate) fn clear(path: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// The fix rounds a group has used: the (description hash, round) of every R
/// task the reviews added. Stored as `<data_dir>/group-fix-<number>.json`, not in
/// [`OpenGroup`]: that record is replaced whenever HEAD moves and does not exist
/// before the first commit, so a count kept there could reset and loop. Tasks are
/// matched by description hash only, as move, indent and remove renumber IDs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct GroupFixRecord {
    pub tasks: Vec<(String, u32)>,
}

impl GroupFixRecord {
    /// A missing or corrupt file is no record.
    pub(crate) fn load(path: &Path) -> Option<Self> {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
    }

    pub(crate) fn save(&self, path: &Path) -> std::io::Result<()> {
        patok_core::utils::atomic_write::write_atomic(
            path,
            &serde_json::to_string(self).unwrap_or_default(),
        )
    }

    /// A missing file is already clear.
    pub(crate) fn clear(path: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// The record while at least one of its tasks is still in the task file, done
    /// or not; otherwise it is left over from a replaced task file.
    pub(crate) fn live(self, tasks: &[Task]) -> Option<Self> {
        tasks
            .iter()
            .any(|task| {
                let hash = task.description_hash();
                self.tasks.iter().any(|(known, _)| *known == hash)
            })
            .then_some(self)
    }

    /// The round that tasks added by a review would open. Under groupwise review
    /// every such review is one round. Without it the round follows the reviewed
    /// task's own round, so the reviews of the original tasks do not use up the
    /// rounds before any R task ran.
    pub(crate) fn next_round(&self, groupwise: bool, reviewed_hash: &str) -> u32 {
        self.tasks
            .iter()
            .filter(|(hash, _)| groupwise || hash == reviewed_hash)
            .map(|(_, round)| *round)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }
}

/// Updates the open-group record after an in-group commit: `last` becomes
/// the new commit's full SHA, the task joins `members`, and its task dir
/// path is recorded in `task_dirs`. A missing record (the group already
/// closed, or no HEAD when it started) is left alone.
///
/// Whether an interrupted groupwise-review group resumes or starts fresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResumeDecision {
    /// Reuse the open group's base so the review still diffs every commit
    /// of the group.
    Resume,
    /// Start a fresh group at the current HEAD.
    Fresh,
}

/// Returns the pending tasks of the same group number as `number`, in file order.
/// The entry with `current.id` is replaced by `current`. If `current` is missing
/// from `pending`, `current` is inserted first.
pub(crate) fn group_tasks(pending: Vec<Task>, current: &Task, number: &str) -> Vec<Task> {
    let mut tasks: Vec<Task> = pending
        .into_iter()
        .filter(|t| group_number_of(&t.id).as_deref() == Some(number))
        .collect();
    // Replace current if present, or insert it first
    if let Some(index) = tasks.iter().position(|t| t.id == current.id) {
        tasks[index] = current.clone();
    } else {
        tasks.insert(0, current.clone());
    }
    tasks
}

/// Returns the path for the group plan file: `<data_dir>/group-plan-<number>.json`.
#[allow(dead_code)]
pub(crate) fn group_plan_path(data_dir: &Path, number: &str) -> PathBuf {
    data_dir.join(format!("group-plan-{number}.json"))
}

/// Decides whether the open group resumes: the task's leading number matches
/// the record, `head` equals the record's `last`, the record's `base` is an
/// ancestor of HEAD, and the task is a member (its (id, description hash) is
/// in `members`) or a not-yet-run task of the same number (its ID is absent
/// from `members`). Anything else -- a moved HEAD, a non-ancestor base, a
/// different number, or a reused ID whose description hash differs -- starts
/// a fresh group.
pub(crate) fn resume_decision(
    record: &OpenGroup,
    head: &str,
    base_is_ancestor: bool,
    task_id: &str,
    description_hash: &str,
) -> ResumeDecision {
    let number_matches = group_number_of(task_id).is_some_and(|number| number == record.number);
    let is_member = record
        .members
        .iter()
        .any(|(id, member_hash)| id == task_id && member_hash == description_hash);
    let is_unrun = !record.members.iter().any(|(id, _)| id == task_id);
    if number_matches && head == record.last && base_is_ancestor && (is_member || is_unrun) {
        ResumeDecision::Resume
    } else {
        ResumeDecision::Fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The description hash of a one-line task with the given description,
    /// built through the parser like a real task.
    fn hashed(description: &str) -> String {
        patok_core::task::parse(&format!("- [ ] T1.1: {description}\n"))[0].description_hash()
    }

    #[test]
    fn group_deferral_shares_the_leading_number() {
        assert!(group_deferred("T1.1", &["T1.2".into(), "T1.3".into()]));
        assert!(!group_deferred("T1.1", &["T2.1".into()]));
        // The current task never defers itself.
        assert!(!group_deferred("T1.1", &["T1.1".into()]));
        // A single-task group is never deferred.
        assert!(!group_deferred("T1.1", &["T2.1".into(), "T3.1".into()]));
    }

    #[test]
    fn the_progress_token_has_five_positions_and_the_exclamation() {
        assert_eq!(progress(true, true, true, true, true), "[RP.BR]");
        assert_eq!(progress(false, false, true, false, true), "[--.B-]");
        assert_eq!(progress(true, true, true, true, false), "[RP.BR!]");
        assert_eq!(progress(false, false, true, false, false), "[--.B-!]");
        assert_eq!(progress(true, true, false, false, false), "[RP.--!]");
    }

    #[test]
    fn the_open_group_round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("open-group.json");
        let group = OpenGroup {
            number: "1".into(),
            base: "b1a20c1d0e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b".into(),
            last: "7f6e5d4c3b2a1f0e9d8c7b6a5f4e3d2c1b0a9f8e".into(),
            members: vec![
                ("T1.1".into(), hashed("first task description")),
                ("T1.2".into(), "0123456789abcdef0123456789abcdef".into()),
            ],
            task_dirs: vec![
                PathBuf::from("/path/to/T1.1"),
                PathBuf::from("/path/to/T1.2"),
            ],
        };
        group.save(&path).unwrap();
        assert_eq!(OpenGroup::load(&path), Some(group));
        // A missing file (a closed group, a fresh install) is no open group.
        assert_eq!(OpenGroup::load(&dir.path().join("missing.json")), None);
        // A corrupt file is no open group either.
        std::fs::write(dir.path().join("corrupt.json"), "not json").unwrap();
        assert_eq!(OpenGroup::load(&dir.path().join("corrupt.json")), None);
        // Clearing deletes the record; clearing again is already clear.
        OpenGroup::clear(&path).unwrap();
        assert_eq!(OpenGroup::load(&path), None);
        assert!(OpenGroup::clear(&path).is_ok());
    }

    #[test]
    fn an_interrupted_group_resumes_for_a_member_task() {
        let hash = hashed("resume the interrupted group");
        let record = OpenGroup {
            number: "1".into(),
            base: "base".into(),
            last: "c0ffee".into(),
            members: vec![("T1.2".into(), hash.clone())],
            task_dirs: Vec::new(),
        };
        assert_eq!(
            resume_decision(&record, "c0ffee", true, "T1.2", &hash),
            ResumeDecision::Resume
        );
    }

    #[test]
    fn a_moved_head_starts_a_fresh_group() {
        let hash = hashed("resume the interrupted group");
        let record = OpenGroup {
            number: "1".into(),
            base: "base".into(),
            last: "c0ffee".into(),
            members: vec![("T1.2".into(), hash.clone())],
            task_dirs: Vec::new(),
        };
        assert_eq!(
            resume_decision(&record, "head moved on", true, "T1.2", &hash),
            ResumeDecision::Fresh
        );
    }

    #[test]
    fn a_base_that_is_not_an_ancestor_starts_a_fresh_group() {
        let hash = hashed("resume the interrupted group");
        let record = OpenGroup {
            number: "1".into(),
            base: "abandoned".into(),
            last: "c0ffee".into(),
            members: vec![("T1.2".into(), hash.clone())],
            task_dirs: Vec::new(),
        };
        assert_eq!(
            resume_decision(&record, "c0ffee", false, "T1.2", &hash),
            ResumeDecision::Fresh
        );
    }

    #[test]
    fn a_different_leading_number_starts_a_fresh_group() {
        let hash = hashed("a task of another number");
        let record = OpenGroup {
            number: "2".into(),
            base: "base".into(),
            last: "c0ffee".into(),
            members: vec![("T1.2".into(), hash.clone())],
            task_dirs: Vec::new(),
        };
        assert_eq!(
            resume_decision(&record, "c0ffee", true, "T1.2", &hash),
            ResumeDecision::Fresh
        );
        // A malformed task ID has no leading number, so it starts fresh too.
        assert_eq!(
            resume_decision(&record, "c0ffee", true, "no-dot", &hash),
            ResumeDecision::Fresh
        );
    }

    #[test]
    fn a_reused_task_id_with_a_new_description_starts_a_fresh_group() {
        let record = OpenGroup {
            number: "1".into(),
            base: "base".into(),
            last: "c0ffee".into(),
            members: vec![("T1.2".into(), hashed("old description"))],
            task_dirs: Vec::new(),
        };
        assert_eq!(
            resume_decision(
                &record,
                "c0ffee",
                true,
                "T1.2",
                &hashed("a reworded description")
            ),
            ResumeDecision::Fresh
        );
    }

    #[test]
    fn a_not_yet_run_task_of_the_same_number_resumes() {
        let record = OpenGroup {
            number: "1".into(),
            base: "base".into(),
            last: "c0ffee".into(),
            members: vec![("T1.1".into(), "0123456789abcdef0123456789abcdef".into())],
            task_dirs: Vec::new(),
        };
        assert_eq!(
            resume_decision(&record, "c0ffee", true, "T1.2", &hashed("the next task")),
            ResumeDecision::Resume
        );
    }

    #[test]
    fn a_record_without_task_dirs_loads_with_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("open-group.json");
        std::fs::write(
            &path,
            r#"{"number":"1","base":"b","last":"l","members":[["T1.1","h"]]}"#,
        )
        .unwrap();
        let record = OpenGroup::load(&path).unwrap();
        assert!(record.task_dirs.is_empty());
        assert_eq!(record.last_task_dir(), None);
    }

    #[test]
    fn the_fix_record_round_trips_and_counts_rounds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("group-fix-1.json");
        let record = GroupFixRecord {
            tasks: vec![(hashed("first fix"), 1), (hashed("second fix"), 2)],
        };
        record.save(&path).unwrap();
        assert_eq!(GroupFixRecord::load(&path), Some(record.clone()));
        let tasks = patok_core::task::parse("- [x] R1.2: first fix\n");
        assert_eq!(record.clone().live(&tasks), Some(record.clone()));
        let others = patok_core::task::parse("- [ ] T1.1: unrelated\n");
        assert_eq!(record.clone().live(&others), None);
        assert_eq!(record.next_round(true, &hashed("unrecorded")), 3);
        assert_eq!(record.next_round(false, &hashed("unrecorded")), 1);
        assert_eq!(record.next_round(false, &hashed("first fix")), 2);
        GroupFixRecord::clear(&path).unwrap();
        assert!(GroupFixRecord::clear(&path).is_ok());
        assert_eq!(GroupFixRecord::load(&path), None);
    }

    #[test]
    fn the_last_task_dir_is_the_latest_joined() {
        let record = OpenGroup {
            number: "1".into(),
            base: "base".into(),
            last: "last".into(),
            members: vec![],
            task_dirs: vec![
                PathBuf::from("/session1/T1.1"),
                PathBuf::from("/session1/T1.2"),
                PathBuf::from("/session2/T1.2"),
            ],
        };
        assert_eq!(record.last_task_dir(), Some(Path::new("/session2/T1.2")));
    }
}

#[cfg(test)]
mod saved_group_record_tests {
    use super::*;

    fn hashed(description: &str) -> String {
        patok_core::task::parse(&format!("- [ ] T1.1: {description}\n"))[0].description_hash()
    }

    #[test]
    fn saved_group_record_round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("group-research-1.json");
        let record = SavedGroupRecord {
            covered: vec![
                ("T1.1".into(), hashed("first task description")),
                ("T1.2".into(), hashed("second task description")),
            ],
            text: "A test research report.".into(),
        };
        record.save(&path).unwrap();
        assert_eq!(SavedGroupRecord::load(&path), Some(record.clone()));
        // Old format with "report" key still loads
        let old_path = dir.path().join("old-format.json");
        std::fs::write(
            &old_path,
            r#"{"covered":[["T1.1","abc"]],"report":"old text"}"#,
        )
        .unwrap();
        let loaded: Option<SavedGroupRecord> = std::fs::read_to_string(&old_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok());
        assert!(loaded.is_some());
        let loaded = loaded.unwrap();
        assert_eq!(loaded.text, "old text");
        // A missing file returns None.
        assert_eq!(
            SavedGroupRecord::load(&dir.path().join("missing.json")),
            None
        );
        // A corrupt file returns None.
        std::fs::write(dir.path().join("corrupt.json"), "not json").unwrap();
        assert_eq!(
            SavedGroupRecord::load(&dir.path().join("corrupt.json")),
            None
        );
    }

    #[test]
    fn covers_returns_true_for_matching_task() {
        let saved = SavedGroupRecord {
            covered: vec![("T1.1".into(), hashed("first task description"))],
            text: "report".into(),
        };
        let task = patok_core::task::parse("- [ ] T1.1: first task description\n")[0].clone();
        assert!(saved.covers(&task));
    }

    #[test]
    fn covers_returns_false_for_changed_description() {
        let saved = SavedGroupRecord {
            covered: vec![("T1.1".into(), hashed("old description"))],
            text: "report".into(),
        };
        let task = patok_core::task::parse("- [ ] T1.1: new description\n")[0].clone();
        assert!(!saved.covers(&task));
    }

    #[test]
    fn covers_returns_false_for_different_task_id() {
        let saved = SavedGroupRecord {
            covered: vec![("T1.1".into(), hashed("description"))],
            text: "report".into(),
        };
        let task = patok_core::task::parse("- [ ] T1.2: description\n")[0].clone();
        assert!(!saved.covers(&task));
    }

    #[test]
    fn clear_deletes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("group-research-1.json");
        let record = SavedGroupRecord {
            covered: vec![],
            text: "test".into(),
        };
        record.save(&path).unwrap();
        assert!(path.exists());
        SavedGroupRecord::clear(&path).unwrap();
        assert!(!path.exists());
        // Clearing again is already clear.
        assert!(SavedGroupRecord::clear(&path).is_ok());
    }

    #[test]
    fn group_tasks_filters_and_replaces_current() {
        let tasks = vec![
            patok_core::task::parse("- [ ] T1.1: first\n")[0].clone(),
            patok_core::task::parse("- [ ] T1.2: second\n")[0].clone(),
            patok_core::task::parse("- [ ] T2.1: other\n")[0].clone(),
        ];
        let current = patok_core::task::parse("- [ ] T1.1: updated first\n")[0].clone();
        let result = group_tasks(tasks, &current, "1");
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].id, "T1.1");
        assert_eq!(result[1].id, "T1.2");
        // Current was replaced
        assert_eq!(result[0].description, "updated first");
    }

    #[test]
    fn group_tasks_inserts_missing_current() {
        let tasks = vec![patok_core::task::parse("- [ ] T1.2: second\n")[0].clone()];
        let current = patok_core::task::parse("- [ ] T1.1: first\n")[0].clone();
        let result = group_tasks(tasks, &current, "1");
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].id, "T1.1");
        assert_eq!(result[1].id, "T1.2");
    }

    #[test]
    fn group_tasks_keeps_file_order() {
        // Neither lexicographic (T1.10 before T1.2) nor numeric order: the
        // file's order is the order the tasks are built in.
        let tasks =
            patok_core::task::parse("- [ ] T1.3: third\n- [ ] T1.2: second\n- [ ] T1.10: tenth\n");
        let current = tasks[0].clone();
        let ids: Vec<String> = group_tasks(tasks, &current, "1")
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, ["T1.3", "T1.2", "T1.10"]);
    }

    #[test]
    fn group_plan_path_returns_correct_path() {
        let path = Path::new("/data");
        let result = group_plan_path(path, "1");
        assert_eq!(result, Path::new("/data/group-plan-1.json"));
    }
}
