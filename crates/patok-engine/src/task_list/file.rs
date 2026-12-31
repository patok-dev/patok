//! Reading and atomically rewriting the task file.

use std::collections::{HashMap, HashSet};
use std::io;
use std::ops::Range;
use std::path::Path;

use patok_core::task::{self, Task};
use patok_core::utils::atomic_write::write_atomic;

use patok_core::task::{CHECKED, UNCHECKED, split_id};

pub fn load(path: &Path) -> io::Result<Vec<Task>> {
    Ok(task::parse(&std::fs::read_to_string(path)?))
}

/// Merges the task file's current tasks into the in-memory queue. New tasks
/// are added in file order, pending tasks missing from the file are dropped, and pending ones
/// take the file's description and line number. Completed tasks and the `running` task are
/// never touched (the running one only follows the file when it was ticked there).
pub fn reconcile(memory: &[Task], file: Vec<Task>, running: Option<&str>) -> Vec<Task> {
    let find = |id: &str| memory.iter().position(|t| !t.is_malformed() && t.id == id);
    let mut merged: Vec<Task> = Vec::with_capacity(file.len());
    let mut in_file = HashSet::new();
    for ft in file {
        let kept = find(&ft.id)
            .map(|i| &memory[i])
            .filter(|m| m.done || (running == Some(m.id.as_str()) && !ft.done));
        if let Some(m) = kept {
            in_file.insert(m.id.clone());
            merged.push(m.clone());
        } else {
            if !ft.is_malformed() {
                in_file.insert(ft.id.clone());
            }
            merged.push(ft);
        }
    }
    // Completed and running tasks that vanished from the file stay, after their predecessor.
    for (i, m) in memory.iter().enumerate() {
        let protected = m.done || running == Some(m.id.as_str());
        if m.is_malformed() || !protected || in_file.contains(&m.id) {
            continue;
        }
        let at = memory[..i]
            .iter()
            .rev()
            .find_map(|p| {
                merged
                    .iter()
                    .position(|t| !p.is_malformed() && t.id == p.id)
            })
            .map_or(0, |pos| pos + 1);
        merged.insert(at, m.clone());
    }
    merged
}

/// Header of a task file the engine creates itself.
const MINIMAL_HEADER: &str = "# Tasks\n";

/// Returns the task file's text, first creating the file with a minimal header if it does
/// not exist.
pub fn read_or_create(path: &Path) -> io::Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            write_atomic(path, MINIMAL_HEADER)?;
            Ok(MINIMAL_HEADER.to_string())
        }
        other => other,
    }
}

/// Ticks `task` in the file at `path`. Returns whether a matching unchecked line was found;
/// when none is, nothing is written (the task was already checked or the file moved on).
#[cfg(test)]
pub(crate) fn mark_done(path: &Path, task: &Task) -> io::Result<bool> {
    let text = std::fs::read_to_string(path)?;
    let Some(updated) = task::mark_done(&text, task) else {
        return Ok(false);
    };
    write_atomic(path, &updated)?;
    Ok(true)
}

/// Writes the task's five-position progress token into its line, and ticks the line when `done`. The
/// token sits between the ID's colon and the description, replacing a token
/// already there; this is the last mutation before the commit, so it runs
/// under the task-file lock. Returns whether the task's line was found; when
/// none is, nothing is written. Every line except the target survives
/// byte-identical (T77.1): line endings -- `\n`, `\r\n` or none on an
/// unterminated last line -- are preserved, and nothing is normalized.
pub fn write_progress(path: &Path, task: &Task, token: &str, done: bool) -> io::Result<bool> {
    let text = std::fs::read_to_string(path)?;
    let lines: Vec<&str> = text.lines().collect();
    let Some(index) = task::task_line(&lines, task) else {
        return Ok(false);
    };
    let mut updated = String::with_capacity(text.len() + token.len());
    for (i, line) in text.split_inclusive('\n').enumerate() {
        if i == index {
            // The line's own terminator is kept, whatever it is.
            let (content, terminator) = line_line_ending(line);
            updated.push_str(&with_progress(content, token, done));
            updated.push_str(terminator);
        } else {
            updated.push_str(line);
        }
    }
    write_atomic(path, &updated)?;
    Ok(true)
}

/// Splits one `split_inclusive('\n')` piece into its content and line ending:
/// `\n`, `\r\n`, or nothing on an unterminated final line.
fn line_line_ending(line: &str) -> (&str, &str) {
    match line.strip_suffix('\n') {
        Some(content) => match content.strip_suffix('\r') {
            Some(stripped) => (stripped, "\r\n"),
            None => (content, "\n"),
        },
        None => (line, ""),
    }
}

/// Inserts one `R<group>.<n>` task per description after the last task of the
/// reviewed task's group, numbering past the group's highest task anywhere in the
/// file. Returns the new text and IDs, or `None` when the reviewed task's line is
/// not found. No existing line changes.
pub(crate) fn insert_fix_tasks(
    text: &str,
    reviewed: &Task,
    descriptions: &[String],
) -> Option<(String, Vec<String>)> {
    let number = reviewed.group_number()?;
    let lines: Vec<&str> = text.lines().collect();
    let mut anchor = task::task_line(&lines, reviewed)?;
    let tasks = task::parse(text);
    let indent = |line: &str| line.len() - line.trim_start().len();
    for later in &tasks {
        let index = later.line - 1;
        // A deeper checkbox is a sub-item of the task above it.
        if index <= anchor || indent(lines[index]) > indent(lines[anchor]) {
            continue;
        }
        if later.group_number().as_deref() != Some(number.as_str()) {
            break;
        }
        anchor = index;
    }
    let mut end = anchor;
    for (index, line) in lines.iter().enumerate().skip(anchor + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if indent(line) <= indent(lines[anchor]) {
            break;
        }
        end = index;
    }
    let highest = tasks
        .iter()
        .filter(|t| t.group_number().as_deref() == Some(number.as_str()))
        .filter_map(|t| t.id.rsplit_once('.')?.1.parse::<u64>().ok())
        .max()
        .unwrap_or(0);

    let pieces: Vec<&str> = text.split_inclusive('\n').collect();
    let ending = match line_line_ending(pieces[anchor]).1 {
        "" if text.contains("\r\n") => "\r\n",
        "" => "\n",
        ending => ending,
    };
    let leading = &lines[anchor][..indent(lines[anchor])];
    let mut updated = pieces[..=end].concat();
    if !updated.ends_with('\n') {
        updated.push_str(ending);
    }
    let mut ids = Vec::new();
    let mut minor = highest;
    for description in descriptions {
        minor = minor.saturating_add(1);
        let id = format!("R{number}.{minor}");
        updated.push_str(&format!("{leading}{UNCHECKED}{id}: {description}{ending}"));
        ids.push(id);
    }
    updated.push_str(&pieces[end + 1..].concat());
    Some((updated, ids))
}

/// Appends `line` as the next line of the task file (T76.1's append, moved
/// here for T77.1 so the engine's inject path and the shell share one append
/// primitive): a single O_APPEND write, prefixed with a separating newline
/// only when the existing file is non-empty without a trailing one, so the
/// text lands exactly as given as one fresh line and no existing byte
/// changes. Returns the exact chunk written, which the engine records in its
/// injected-chunk ledger.
pub fn append_line(path: &Path, line: &str) -> io::Result<String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    // A separating newline is needed only after an existing last line that
    // does not end with one; a fresh or empty file starts the line itself.
    let mut prefix = "";
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > 0 {
        let mut file = std::fs::File::open(path)?;
        let mut last = [0u8];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            prefix = "\n";
        }
    }
    let mut chunk = String::with_capacity(prefix.len() + line.len() + 1);
    chunk.push_str(prefix);
    chunk.push_str(line);
    chunk.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)?;
    file.write_all(chunk.as_bytes())?;
    Ok(chunk)
}

/// `R` (review findings) and `D` (discovery) tasks share their group's
/// numbering with `T` tasks; only `H` lines, bare numbers and malformed
/// lines don't count.
fn is_numbered_origin(origin: Option<char>) -> bool {
    matches!(origin, Some('T' | 'R' | 'D'))
}

/// The next unused group number for an injected or discovered line (T77.1):
/// one past the highest major number of a well-formed `T`-, `R`- or
/// `D`-prefixed task line in `file`, or 1 when the file has none. Completed
/// and pending lines count alike; `H`- and bare-numbered and malformed lines
/// are ignored.
pub fn next_task_number(file: &str) -> usize {
    task::parse(file)
        .iter()
        .filter(|t| !t.is_malformed() && is_numbered_origin(t.origin))
        .filter_map(|t| {
            t.id[1..]
                .split_once('.')
                .and_then(|(major, _)| major.parse::<usize>().ok())
        })
        .max()
        .map_or(1, |highest| highest + 1)
}

/// The last task group of a task file (T1.1): the well-formed `T`, `R` and
/// `D` tasks sharing the highest major number, in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastGroup {
    /// The group's leading number `N`.
    pub number: usize,
    /// The group's task lines in file order, each with its done state.
    pub tasks: Vec<Task>,
    /// The highest minor number `M` in the group.
    pub highest_minor: usize,
    /// How many of the group's tasks are still unchecked.
    pub pending: usize,
}

/// Summarizes the last group of `file` (T1.1): the group with the highest
/// major number of a well-formed `T`-, `R`- or `D`-prefixed task line, the
/// same number [`next_task_number`] counts past. `None` when `file` has no
/// well-formed `T`, `R` or `D` task. `H`- and bare-numbered and malformed
/// lines are ignored, as in [`next_task_number`].
pub fn last_group(file: &str) -> Option<LastGroup> {
    let numbered: Vec<(usize, usize, Task)> = task::parse(file)
        .into_iter()
        .filter(|t| !t.is_malformed() && is_numbered_origin(t.origin))
        .filter_map(|t| t_id_numbers(&t.id).map(|(major, minor)| (major, minor, t)))
        .collect();
    let number = numbered.iter().map(|(major, _, _)| *major).max()?;
    let (minors, tasks): (Vec<usize>, Vec<Task>) = numbered
        .into_iter()
        .filter(|(major, _, _)| *major == number)
        .map(|(_, minor, t)| (minor, t))
        .unzip();
    Some(LastGroup {
        number,
        highest_minor: minors.into_iter().max().unwrap_or(0),
        pending: tasks.iter().filter(|t| !t.done).count(),
        tasks,
    })
}

/// The major and minor numbers of a `T<major>.<minor>` id, or `None` when
/// either half is not a number.
fn t_id_numbers(id: &str) -> Option<(usize, usize)> {
    let (major, minor) = id.get(1..)?.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Normalizes the add dialog's confirmed plain-add input (T77.1) into a
/// well-formed unchecked task line: the trimmed text gains the
/// `- [ ] ` checkbox when it does not already start with it, and a fresh
/// `T<N>.1: ` or `R<N>.1: ` id -- with `N` from [`next_task_number`] over
/// `file`, which counts `T`, `R` and `D` groups alike -- when
/// the checkbox-stripped remainder does not already start with a
/// well-formed `T`- or `R`-prefixed id (a `D`-prefixed one is treated as
/// description text and wrapped in a fresh `T` id). A text that already carries both is
/// returned with only the whitespace trimming, and a text with other text
/// before them is treated as a plain description and gains a fresh id.
/// Never reads or writes the file; the caller reads it under the
/// task-file lock first.
pub fn normalize_injected(text: &str, file: &str) -> String {
    let trimmed = text.trim();
    let rest = match task::split_checkbox(trimmed) {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    // Only a `T` or `R` id already starting the text is kept; a `D` id is
    // description text and gains a fresh `T` id (T28.1).
    let has_id = split_id(rest).is_some_and(|(_, origin, _)| matches!(origin, Some('T' | 'R')));
    if has_id {
        return format!("{UNCHECKED}{rest}");
    }
    format!("{UNCHECKED}T{}.1: {rest}", next_task_number(file))
}

/// One task line with the progress token inserted after the ID's colon (a
/// token already there is replaced), optionally ticked. A line already checked
/// is returned unchanged.
fn with_progress(line: &str, token: &str, done: bool) -> String {
    let Some((checked, rest)) = task::split_checkbox(line) else {
        return line.to_string();
    };
    if checked {
        return line.to_string();
    }
    let Some((id, _, description)) = split_id(rest) else {
        return line.to_string();
    };
    let description = strip_progress_token(description.trim());
    let mut updated = String::with_capacity(line.len() + token.len());
    updated.push_str(if done { CHECKED } else { UNCHECKED });
    updated.push_str(id);
    updated.push_str(": ");
    updated.push_str(token);
    if !description.is_empty() {
        updated.push(' ');
        updated.push_str(description);
    }
    updated
}

/// Strips a progress token standing between the ID's colon and the
/// description, so a replaced token does not pile up.
fn strip_progress_token(description: &str) -> &str {
    patok_core::task::strip_progress(description)
}

/// Checks the planner's result: `after` must be `before` plus appended content, and every task
/// line in the appended part must be unchecked with a well-formed `T`-prefixed ID that is
/// unique in the whole file. Existing `H` and `D` lines in `before` are untouched and stay
/// valid. Each appended group number must join the last group or open the next one (T2.1).
/// Returns the number of tasks added.
#[cfg(test)]
pub(crate) fn validate_append(before: &str, after: &str) -> Result<usize, String> {
    validate_append_ids(before, after).map(|ids| ids.len())
}

/// Like [`validate_append`], but returns the IDs of the appended tasks in file order instead
/// of their count. The engine remembers these as the session's UI-added task IDs.
#[cfg(test)]
pub(crate) fn validate_append_ids(before: &str, after: &str) -> Result<Vec<String>, String> {
    validate_appended_ignoring(before, after, &[], 'T', "planner")
}

/// The discovery round's variant of [`validate_append_ids`]: appended tasks must carry
/// `D`-prefixed IDs; an appended `T`, `H` or bare-number ID is a violation.
#[cfg(test)]
pub(crate) fn validate_discovery_append_ids(
    before: &str,
    after: &str,
) -> Result<Vec<String>, String> {
    validate_appended_ignoring(before, after, &[], 'D', "discovery")
}

/// The planner append check with the injected-chunk accounting of T77.1: the
/// exact chunks the engine itself appended through `inject_task` during the
/// session are filtered out of the appended region first, so an injected
/// line -- whatever its shape -- neither fails the session's append
/// validation nor counts as one of the session's tasks. Appended group
/// numbers must join the last group or open the next one (T2.1).
pub fn validate_append_ignoring(
    before: &str,
    after: &str,
    injected: &[String],
) -> Result<Vec<String>, String> {
    validate_appended_ignoring(before, after, injected, 'T', "planner")
}

/// The discovery round's variant of [`validate_append_ignoring`].
pub fn validate_discovery_append_ignoring(
    before: &str,
    after: &str,
    injected: &[String],
) -> Result<Vec<String>, String> {
    validate_appended_ignoring(before, after, injected, 'D', "discovery")
}

/// Renumbers the discovered tasks of an accepted discovery round whose group
/// number collides with a line injected during the session (R28.2). The
/// session's prompt wrote its numbering before the inject landed, so a
/// discovered `D` task can share its group number with the injected line and
/// pass validation; the colliding discovered groups -- and every discovered
/// group after them, to keep the groups ascending -- are moved past
/// everything in the file. The tasks are kept, not discarded.
///
/// `before` is the round's baseline, `after` the validated file text and
/// `injected` the chunks the engine appended through `inject_task` since the
/// run started. The function is only called on text that already passed
/// [`validate_discovery_append_ignoring`]. It returns the new file text and
/// all discovered ids in file order, or `None` when no group number
/// collides.
///
/// Rules:
/// - The appended part is `after` without the `before` prefix. Each injected
///   chunk is located in it once per ledger entry, skipping ranges already
///   claimed; unmatched chunks (for example ones injected before the round,
///   already part of `before`) are ignored. Everything outside the claimed
///   ranges is discovered text.
/// - The injected majors are the group numbers of the well-formed `T`, `R`
///   and `D` tasks in the injected slices, the discovered majors those in
///   the remaining slices. The smallest major present in both sets is the
///   collision; without one, `None` is returned.
/// - Every discovered major from the collision up is mapped, in ascending
///   order, to [`next_task_number`] of `after`, +1, and so on -- a number
///   past everything in `before`, the injected lines and the discovered
///   lines. Groups below the collision keep their number.
/// - The text is rebuilt as `before` plus the appended part in its original
///   order: injected ranges are copied byte for byte, and in discovered
///   slices only the `major.minor` digits of a mapped line are rewritten
///   (its minor kept), so line endings, an unterminated last line, progress
///   tokens and descriptions survive unchanged. No line of `before` is ever
///   touched.
pub(crate) fn renumber_colliding_discovered(
    before: &str,
    after: &str,
    injected: &[String],
) -> Option<(String, Vec<String>)> {
    let appended = after.strip_prefix(before)?;
    // Locate each injected chunk in the appended part: one occurrence per
    // ledger entry, skipping ranges already claimed.
    let mut claimed: Vec<Range<usize>> = Vec::new();
    for chunk in injected {
        if chunk.is_empty() {
            continue;
        }
        let found = appended
            .match_indices(chunk.as_str())
            .map(|(at, _)| at..at + chunk.len())
            .find(|range| {
                !claimed
                    .iter()
                    .any(|c| c.start < range.end && range.start < c.end)
            });
        if let Some(range) = found {
            claimed.push(range);
        }
    }
    claimed.sort_by_key(|range| range.start);
    // The appended part as alternating discovered/injected slices.
    let mut slices: Vec<(bool, Range<usize>)> = Vec::new();
    let mut pos = 0;
    for range in &claimed {
        if pos < range.start {
            slices.push((false, pos..range.start));
        }
        slices.push((true, range.clone()));
        pos = range.end;
    }
    if pos < appended.len() {
        slices.push((false, pos..appended.len()));
    }
    let majors = |text: &str| {
        task::parse(text)
            .iter()
            .filter(|t| !t.is_malformed() && is_numbered_origin(t.origin))
            .filter_map(|t| t_id_numbers(&t.id).map(|(major, _)| major as u64))
            .collect::<HashSet<u64>>()
    };
    let mut injected_majors = HashSet::new();
    let mut discovered_majors = HashSet::new();
    for (is_injected, range) in &slices {
        let slice = &appended[range.clone()];
        if *is_injected {
            injected_majors.extend(majors(slice));
        } else {
            discovered_majors.extend(majors(slice));
        }
    }
    let lowest = *discovered_majors.intersection(&injected_majors).min()?;
    // Map every discovered major from the collision up, ascending, to a
    // number past everything in the file.
    let mut mapping: HashMap<u64, u64> = HashMap::new();
    let mut next = next_task_number(after) as u64;
    let mut colliding: Vec<u64> = discovered_majors
        .iter()
        .filter(|major| **major >= lowest)
        .copied()
        .collect();
    colliding.sort_unstable();
    for major in colliding {
        mapping.insert(major, next);
        next = next.saturating_add(1);
    }
    // Rebuild: `before`, then the appended part in its original order.
    let mut text = String::with_capacity(after.len() + 8);
    text.push_str(before);
    let mut ids = Vec::new();
    for (is_injected, range) in &slices {
        let slice = &appended[range.clone()];
        if *is_injected {
            text.push_str(slice);
            continue;
        }
        for line in slice.split_inclusive('\n') {
            let rewritten = match parse_numbered(line, None) {
                Some(numbered) => match mapping.get(&numbered.major) {
                    Some(major) => format!(
                        "{}{}.{}{}",
                        &line[..numbered.start],
                        major,
                        numbered.minor,
                        &line[numbered.end..]
                    ),
                    None => line.to_string(),
                },
                None => line.to_string(),
            };
            if let Some((id, _, _)) =
                task::split_checkbox(&rewritten).and_then(|(_, rest)| split_id(rest))
            {
                ids.push(id.to_string());
            }
            text.push_str(&rewritten);
        }
    }
    Some((text, ids))
}

/// The shared append check: `after` must be `before` plus appended content, and every task
/// line in the appended part must be unchecked with a well-formed `prefix`-prefixed ID that
/// is unique in the whole file. Lines with other prefixes in `before` are untouched and stay
/// valid. Returns the IDs of the appended tasks in file order.
///
/// `injected` holds the exact chunks the engine appended through
/// `inject_task` since the run started (T77.1): each is removed from the
/// appended region -- one occurrence per record, unmatched records ignored
/// -- before the remainder is validated, so a line injected mid-session
/// (even a malformed or duplicate one) is not this run's doing and does not
/// reject it.
///
/// In planner mode (`prefix == 'T'`, T2.1) each appended `T` task must join
/// the last group, the group the injected lines reached, or open the next
/// number; the baseline advances past every accepted task, so a multi-group
/// queue can be created in one run. An older group or a skipped number
/// rejects the run. Discovery `D` appends are not group-checked.
fn validate_appended_ignoring(
    before: &str,
    after: &str,
    injected: &[String],
    prefix: char,
    role: &str,
) -> Result<Vec<String>, String> {
    let Some(appended) = after.strip_prefix(before) else {
        return Err(format!(
            "the {role} changed existing content of the task file"
        ));
    };
    if !before.is_empty()
        && !before.ends_with('\n')
        && !appended.is_empty()
        && !appended.starts_with('\n')
    {
        return Err(format!(
            "the {role} changed the last existing line of the task file"
        ));
    }
    let mut remaining = appended.to_string();
    for chunk in injected {
        if let Some(at) = remaining.find(chunk.as_str()) {
            remaining.replace_range(at..at + chunk.len(), "");
        }
    }
    let mut seen: HashSet<String> = task::parse(before)
        .into_iter()
        .filter(|t| !t.is_malformed())
        .map(|t| t.id)
        .collect();
    let added = task::parse(&remaining);
    let mut last = last_group(before).map(|g| g.number);
    let mut top = last_group(&format!("{before}{}", injected.concat()))
        .map(|g| g.number)
        .max(last);
    for t in &added {
        if t.is_malformed() {
            return Err(format!(
                "the {role} added a task without a valid ID: {}",
                t.raw.trim()
            ));
        }
        if t.origin != Some(prefix) {
            return Err(format!(
                "the {role} added a task without a {prefix}-prefixed ID (only {prefix} tasks \
                 may be appended, not other prefixes or bare numbers): {}",
                t.raw.trim()
            ));
        }
        if t.done {
            return Err(format!(
                "the {role} added an already checked task: {}",
                t.id
            ));
        }
        if prefix == 'T'
            && let Some((g, _)) = t_id_numbers(&t.id)
        {
            let next = top.map_or(1, |n| n + 1);
            if Some(g) != last && Some(g) != top && g != next {
                let hint = match top {
                    Some(n) => format!("join group {n} or open group {next}"),
                    None => format!("open group {next}"),
                };
                return Err(if g > next {
                    format!("the {role} skipped a task group number: {} ({hint})", t.id)
                } else {
                    format!(
                        "the {role} reused an older task group number: {} ({hint})",
                        t.id
                    )
                });
            }
            last = last.max(Some(g));
            top = top.max(Some(g));
        }
        if !seen.insert(t.id.clone()) {
            return Err(format!("the {role} added a duplicate task ID: {}", t.id));
        }
    }
    Ok(added.into_iter().map(|t| t.id).collect())
}

/// Puts `before` back as the task file after a rejected append-style run,
/// keeping the recorded injected chunks (T77.1): each chunk already contained
/// in `before` -- the line was injected before the run started -- is skipped;
/// the rest are re-appended verbatim in recorded order, so a line injected
/// during the session survives the restore at the end of the file.
pub fn restore_keeping(path: &Path, before: &str, injected: &[String]) -> io::Result<()> {
    use std::io::Write;
    write_atomic(path, before)?;
    let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
    for chunk in injected {
        if before.contains(chunk.as_str()) {
            continue;
        }
        file.write_all(chunk.as_bytes())?;
    }
    Ok(())
}

/// Returns true if `after` has changed beyond the injected chunks.
/// It checks if `after` does not start with `before`, or if anything is left
/// in the appended part after removing each injected chunk once.
/// This mirrors the chunk removal logic in `validate_appended_ignoring`.
pub fn changed_beyond_injected(before: &str, after: &str, injected: &[String]) -> bool {
    let Some(appended) = after.strip_prefix(before) else {
        return true;
    };
    let mut remaining = appended.to_string();
    for chunk in injected {
        if let Some(at) = remaining.find(chunk.as_str()) {
            remaining.replace_range(at..at + chunk.len(), "");
        }
    }
    !remaining.is_empty()
}

/// How many of the most recent completed task lines the startup cleanup keeps.
pub const KEEP_COMPLETED: usize = 5;

/// The startup cleanup (T72.1), as a pure function of the file text: removes
/// checked task lines of finished groups (every task of the group checked),
/// except the last [`KEEP_COMPLETED`] checked lines in file order and every
/// line of the last group. Unchecked lines, unfinished groups and non-task
/// lines are never touched. A `## ` section header whose section (from the
/// heading line to the next heading line or end of file) is left with no task
/// lines is removed too (T79.1), whether the pruning emptied the section or
/// it was already empty, so no dangling heading is left over an empty
/// section; a heading whose section keeps at least one task line (pending,
/// unchecked or kept completed) always stays. Blank lines that a heading
/// removal would double up are dropped. Every kept line survives
/// byte-identical. Returns `None` when no line is removed, so nothing needs
/// to be written.
pub fn cleanup_text(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    // Per line index: the group and done state of a task line with a
    // well-formed ID (`None` for everything else, which is never pruned).
    let mut info: Vec<Option<(u32, bool)>> = vec![None; lines.len()];
    let mut groups: HashMap<u32, bool> = HashMap::new();
    let mut checked: Vec<usize> = Vec::new();
    let mut last_group: Option<u32> = None;
    for (i, line) in lines.iter().enumerate() {
        let Some((done, rest)) = task::split_checkbox(line) else {
            continue;
        };
        let Some((id, _, _)) = split_id(rest) else {
            continue;
        };
        // The group is the number before the dot; the origin letter is ignored.
        let Some(group) = id
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .split_once('.')
            .and_then(|(major, _)| major.parse::<u32>().ok())
        else {
            continue;
        };
        groups
            .entry(group)
            .and_modify(|all_done| *all_done &= done)
            .or_insert(done);
        if done {
            checked.push(i);
        }
        info[i] = Some((group, done));
        last_group = Some(group);
    }
    // The last KEEP_COMPLETED checked lines by file position are kept.
    let kept_recent: HashSet<usize> = checked[checked.len().saturating_sub(KEEP_COMPLETED)..]
        .iter()
        .copied()
        .collect();
    // The completed-task pruning (T72.1) as a per-line deletion mask.
    let mut deleted: Vec<bool> = vec![false; lines.len()];
    for i in 0..lines.len() {
        deleted[i] = matches!(info[i], Some((group, true))
            if groups[&group] && Some(group) != last_group && !kept_recent.contains(&i));
    }
    prune_empty_headings(&lines, &mut deleted, |_| true);
    let mut cleaned = String::with_capacity(text.len());
    let mut removed = false;
    for (i, line) in lines.iter().enumerate() {
        if deleted[i] {
            removed = true;
        } else {
            cleaned.push_str(line);
        }
    }
    removed.then_some(cleaned)
}

/// Heading removal (T79.1): a section header whose section ends up with
/// no remaining task lines goes too. A heading is literally a line
/// starting with `## ` (no leading-whitespace trim, unlike task lines);
/// its section spans to the next heading line or end of file, always in
/// the original file, so one removal never extends another section.
/// Task-line detection is independent of ID well-formedness: a malformed
/// task line is never pruned, so it keeps its heading. `prune` decides which
/// empty sections may go: the startup cleanup prunes every empty section, a
/// removal only the sections it emptied. Afterwards a deletion run that
/// removed a heading must not leave a doubled blank line where the section
/// was: when the line right before such a run is blank, every blank line
/// right after the run goes too.
fn prune_empty_headings(
    lines: &[&str],
    deleted: &mut [bool],
    prune: impl Fn(std::ops::Range<usize>) -> bool,
) {
    let is_heading = |i: usize| lines[i].starts_with("## ");
    let is_task_line = |i: usize| {
        let trimmed = lines[i].trim_start();
        trimmed.starts_with(UNCHECKED) || trimmed.starts_with(CHECKED)
    };
    let headings: Vec<usize> = (0..lines.len()).filter(|&i| is_heading(i)).collect();
    for (pos, &h) in headings.iter().enumerate() {
        let end = headings.get(pos + 1).copied().unwrap_or(lines.len());
        let has_remaining_task = (h + 1..end).any(|i| is_task_line(i) && !deleted[i]);
        if !has_remaining_task && prune(h + 1..end) {
            deleted[h] = true;
        }
    }
    let mut i = 0;
    while i < lines.len() {
        if !deleted[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && deleted[i] {
            i += 1;
        }
        let cut_heading = (start..i).any(&is_heading);
        if cut_heading && start > 0 && lines[start - 1].trim().is_empty() {
            while i < lines.len() && lines[i].trim().is_empty() {
                deleted[i] = true;
                i += 1;
            }
        }
    }
}

/// Reads the task file at `path`, runs the startup cleanup and atomically
/// rewrites the file when it pruned something. A missing file is a no-op
/// (the file is not created). Returns whether the file was rewritten.
pub fn cleanup_completed(path: &Path) -> io::Result<bool> {
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    match cleanup_text(&text) {
        Some(cleaned) => {
            write_atomic(path, &cleaned)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// The result of [`remove_task`].
#[derive(Debug, PartialEq, Eq)]
pub enum RemoveOutcome {
    /// No well-formed task line carries the id; nothing was written.
    NotFound,
    /// A matching line is checked: the removal is refused, nothing was written.
    Completed,
    /// The matching unchecked line(s) were removed and the file rewritten.
    Removed,
}

/// Removes every unchecked task line whose well-formed ID equals `id`
/// (T98.1), including duplicates. A matching checked line refuses the
/// removal ([`RemoveOutcome::Completed`]); no matching line at all is
/// [`RemoveOutcome::NotFound`]. Malformed lines (no well-formed ID) never
/// match.
///
/// A `## ` heading whose section held a removed line and now has no task
/// line is removed too, with the same blank-line collapse as the startup
/// cleanup; prose under a pruned heading stays. The remaining pending ids
/// are re-sequenced with [`renumber_pending`], so ids after the last done or
/// running task stay contiguous. `running` is passed through so the running
/// task's id and group number never change. Refusing removal of the running
/// task itself is the caller's job (`TaskList::remove` does it inside the
/// file lock). Every line that is neither deleted nor renumbered survives
/// byte-identical, CRLF and unterminated last lines included.
pub fn remove_text(text: &str, id: &str, running: Option<&str>) -> Result<String, RemoveOutcome> {
    remove_lines(text, id, running).map(|(updated, _)| updated)
}

/// Like [`remove_text`], but also returns the per-line deletion mask, indexed
/// by `text.split_inclusive('\n')` (a pruned heading and the blank lines its
/// removal collapsed are deleted too). `renumber_pending` only rewrites id
/// digits, so line `i` of `text`, when not deleted, is line (the number of
/// kept lines before `i`) of the returned text -- the correspondence
/// [`rebase_removal`] relies on.
pub(crate) fn remove_lines(
    text: &str,
    id: &str,
    running: Option<&str>,
) -> Result<(String, Vec<bool>), RemoveOutcome> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    // Per-line deletion mask. A line matches when, after leading whitespace
    // and the checkbox, its ID is well-formed and equals `id`; a checked
    // match refuses the whole removal.
    let mut matched = vec![false; lines.len()];
    let mut completed = false;
    for (i, line) in lines.iter().enumerate() {
        let Some((checked, rest)) = task::split_checkbox(line) else {
            continue;
        };
        if split_id(rest).is_some_and(|(found, _, _)| found == id) {
            if checked {
                completed = true;
            } else {
                matched[i] = true;
            }
        }
    }
    if completed {
        return Err(RemoveOutcome::Completed);
    }
    if !matched.iter().any(|&m| m) {
        return Err(RemoveOutcome::NotFound);
    }
    let mut deleted = matched.clone();
    // Only a section that held a removed line may be pruned; an already
    // empty heading elsewhere is left for the startup cleanup.
    prune_empty_headings(&lines, &mut deleted, |r| r.into_iter().any(|i| matched[i]));
    let mut updated = String::with_capacity(text.len());
    for (i, line) in lines.iter().enumerate() {
        if !deleted[i] {
            updated.push_str(line);
        }
    }
    Ok((renumber_pending(&updated, running), deleted))
}

/// Applies [`remove_text`] to the file at `path`, atomically rewriting it on
/// success. Nothing is written for a refusal or a miss, and a missing file
/// reads as `NotFound` and is not created.
pub fn remove_task(path: &Path, id: &str, running: Option<&str>) -> io::Result<RemoveOutcome> {
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(RemoveOutcome::NotFound),
        other => other?,
    };
    match remove_text(&text, id, running) {
        Err(outcome) => Ok(outcome),
        Ok(updated) => {
            write_atomic(path, &updated)?;
            Ok(RemoveOutcome::Removed)
        }
    }
}

/// Rebases an append-style run's recorded task-file baseline and the
/// injected-chunk ledger onto an accepted engine removal, so the removal
/// survives the run's post-session check and any restore the way an injected
/// line is accounted for. Pure: the caller has already written `updated`.
///
/// `old` is the live file text before the removal, `updated` the text after
/// it, and `deleted` the mask [`remove_lines`] returned for `old`. `baseline`
/// is the run's currently effective baseline (`None` when no run has
/// snapshotted the file); the new baseline and the rebased ledger are
/// returned.
///
/// The baseline moves only in the clean case -- `old` still starts with it
/// and the baseline's last line is not left hanging -- meaning the agent has
/// not touched the existing lines and the run can still pass. The new
/// baseline is then the lines of `updated` the first `k` lines of `old`
/// became, `k` being the baseline's line count. It is taken from the result
/// of removing the task from the *live* file, not replayed on the baseline:
/// a heading the removed task shared with the agent's appends stays alive in
/// the live file and must stay in the baseline. Otherwise the agent has
/// already changed existing lines, so the run is rejected either way; the
/// baseline then just loses the removed line ([`remove_text`] on it, or
/// unchanged when that refuses), so a restore still omits the task.
///
/// Each ledger chunk is relocated in `old` -- the last match of its lines
/// (leading separator newline stripped) as consecutive unclaimed lines,
/// searched from line `k` on in the clean case and over the whole file
/// otherwise -- and replaced by the corresponding surviving, possibly
/// renumbered, lines of `updated`, each ending in `\n`. A chunk whose lines
/// did not survive, that sat in the baseline's region (injected before the
/// run), or whose task id is the removed one is dropped, so a restore neither
/// duplicates a renumbered line nor brings a removed one back. A chunk found
/// nowhere is kept unchanged: the agent deleted it, and a restore should
/// bring it back. With no baseline only the ledger is updated, which stops an
/// inject, then remove, then later rejected round from bringing the line
/// back.
pub(crate) fn rebase_removal(
    old: &str,
    updated: &str,
    deleted: &[bool],
    id: &str,
    running: Option<&str>,
    baseline: Option<&str>,
    injected: &[String],
) -> (Option<String>, Vec<String>) {
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    let updated_lines: Vec<&str> = updated.split_inclusive('\n').collect();
    debug_assert_eq!(deleted.len(), old_lines.len());
    // The updated line index of each old line; only kept lines are read
    // through it.
    let mut updated_index = vec![0usize; old_lines.len()];
    let mut kept = 0usize;
    for (i, _) in old_lines.iter().enumerate() {
        updated_index[i] = kept;
        if !deleted[i] {
            kept += 1;
        }
    }
    debug_assert_eq!(kept, updated_lines.len());

    // The clean case: the agent has not changed the existing lines, so the
    // run can still pass and the baseline moves with the removal. The last
    // condition stops an agent's edit of an unterminated last line from being
    // absorbed into the baseline.
    let clean = baseline.is_some_and(|b| {
        old.strip_prefix(b).is_some_and(|rest| {
            b.is_empty() || b.ends_with('\n') || rest.is_empty() || rest.starts_with('\n')
        })
    });
    let k = baseline.map_or(0, |b| b.split_inclusive('\n').count());
    let new_baseline = baseline.map(|b| {
        if clean {
            let mut rebased = String::new();
            let mut kept_before = 0usize;
            for &was_deleted in deleted.iter().take(k.min(old_lines.len())) {
                if was_deleted {
                    continue;
                }
                rebased.push_str(updated_lines[kept_before]);
                kept_before += 1;
            }
            rebased
        } else {
            // The agent already changed existing lines: the run is rejected
            // either way, and the restore must still omit the removed task.
            remove_text(b, id, running).unwrap_or_else(|_| b.to_string())
        }
    });

    // The ledger: relocate each chunk in `old` and follow it into `updated`.
    let search_from = if clean { k } else { 0 };
    let baseline_lines = k.min(old_lines.len());
    let mut claimed = vec![false; old_lines.len()];
    let mut ledger: Vec<String> = Vec::with_capacity(injected.len());
    for chunk in injected {
        let body = chunk.strip_prefix('\n').unwrap_or(chunk.as_str());
        let chunk_lines: Vec<&str> = body.split_inclusive('\n').collect();
        let m = chunk_lines.len();
        // The last match of the chunk's lines as consecutive unclaimed lines
        // of `old`, searching from `search_from` on.
        let mut found = None;
        if m > 0 && old_lines.len() >= m {
            for start in (search_from..=old_lines.len() - m).rev() {
                if (0..m).all(|o| !claimed[start + o] && old_lines[start + o] == chunk_lines[o]) {
                    found = Some(start);
                    break;
                }
            }
        }
        if let Some(start) = found {
            for o in 0..m {
                claimed[start + o] = true;
            }
            // The corresponding surviving, possibly renumbered, lines of
            // `updated`, each terminated.
            let mut replacement = String::new();
            for o in 0..m {
                let i = start + o;
                if deleted[i] {
                    continue;
                }
                let line = updated_lines[updated_index[i]];
                replacement.push_str(line);
                if !line.ends_with('\n') {
                    replacement.push('\n');
                }
            }
            if replacement.is_empty() {
                // None of the chunk's lines survived: drop it, so a restore
                // does not bring the removed line back.
                continue;
            }
            // A leading separator newline is kept only while the baseline it
            // separated from still lacks its own trailing one.
            let leading = chunk.starts_with('\n')
                && new_baseline.as_deref().is_none_or(|b| !b.ends_with('\n'));
            if leading {
                ledger.push(format!("\n{replacement}"));
            } else {
                ledger.push(replacement);
            }
            continue;
        }
        // Not in the searched region. A chunk sitting in the baseline's
        // region was injected before the run: it is part of the baseline, and
        // keeping its old text would make a restore duplicate it after a
        // renumber.
        let in_baseline = m > 0
            && baseline_lines >= m
            && (0..=baseline_lines - m)
                .any(|start| (0..m).all(|o| old_lines[start + o] == chunk_lines[o]));
        if in_baseline {
            continue;
        }
        // The removed task's own line, wherever the agent moved it: drop it.
        let is_removed = chunk_lines.iter().any(|line| {
            task::split_checkbox(line)
                .and_then(|(_, rest)| split_id(rest))
                .is_some_and(|(found, _, _)| found == id)
        });
        if is_removed {
            continue;
        }
        // Found nowhere: the agent deleted the line, and a restore should
        // bring it back.
        ledger.push(chunk.clone());
    }
    (new_baseline, ledger)
}

/// The result of a pending-task edit (T1.1): the shared outcome of edit, remove, move, indent
/// and outdent. Only pending tasks may change; done tasks and the running task are protected
/// because the build loop, the open-group record and reconcile identify them by id.
///
/// The pure text operations return `Result<String, TaskEditOutcome>` (the error is never
/// [`TaskEditOutcome::Ok`]); the path or engine wrappers report [`TaskEditOutcome::Ok`] on
/// success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskEditOutcome {
    /// The edit was applied.
    Ok,
    /// No well-formed task line carries the id.
    NotFound,
    /// The task, or a task the edit would cross or renumber, is checked.
    Completed,
    /// The task is the running one, or the edit would change the running task's group.
    Running,
    /// The edit is malformed or impossible (empty/multi-line text, no neighbour to move to, ...).
    Invalid,
}

/// The `split_inclusive('\n')` line index of the unchecked line of `id` (T1.1), shared by the
/// pending-task edits. Checked in this order: any checked well-formed line with that id is
/// [`TaskEditOutcome::Completed`] (the same rule `remove_task` applies to checked duplicates);
/// an unchecked match while `running == Some(id)` is [`TaskEditOutcome::Running`]; otherwise the
/// first unchecked well-formed match is `Ok(index)`; no match is
/// [`TaskEditOutcome::NotFound`]. Malformed lines never match.
pub fn find_pending(text: &str, id: &str, running: Option<&str>) -> Result<usize, TaskEditOutcome> {
    let mut first = None;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let Some((checked, rest)) = task::split_checkbox(line) else {
            continue;
        };
        if split_id(rest).is_none_or(|(found, _, _)| found != id) {
            continue;
        }
        if checked {
            return Err(TaskEditOutcome::Completed);
        }
        first.get_or_insert(i);
    }
    match first {
        None => Err(TaskEditOutcome::NotFound),
        Some(_) if running == Some(id) => Err(TaskEditOutcome::Running),
        Some(i) => Ok(i),
    }
}

/// Replaces the description of the pending task `id` in place (T1.2), keeping its indentation,
/// checkbox, id and progress token. The new text is trimmed and must be a single non-empty line
/// that does not start with something the parser would read as a progress token, else
/// [`TaskEditOutcome::Invalid`]. Refusals (`Completed`, `Running`, `NotFound`) come from
/// [`find_pending`].
///
/// Only the target line changes; every other line stays byte-identical, including CRLF endings
/// and an unterminated last line. On the target line the whitespace around the token and the
/// description is normalised to the `ID: TOKEN description` shape, and its line ending is kept.
/// The function never touches the file: the caller reads and writes it under the task-file lock.
pub fn edit_task(
    text: &str,
    id: &str,
    description: &str,
    running: Option<&str>,
) -> Result<String, TaskEditOutcome> {
    let new = description.trim();
    if new.is_empty() || new.contains(['\n', '\r']) || strip_progress_token(new) != new {
        return Err(TaskEditOutcome::Invalid);
    }
    let index = find_pending(text, id, running)?;
    let mut updated = String::with_capacity(text.len() + new.len());
    for (i, piece) in text.split_inclusive('\n').enumerate() {
        if i != index {
            updated.push_str(piece);
            continue;
        }
        let (content, ending) = line_line_ending(piece);
        let (_, rest) =
            task::split_checkbox(content).expect("find_pending matched a well-formed line");
        let (_, _, after) = split_id(rest).expect("find_pending matched a well-formed line");
        let head = &content[..content.len() - after.len()];
        let trimmed = after.trim_start();
        let without_token = strip_progress_token(trimmed);
        updated.push_str(head);
        updated.push(' ');
        if without_token.len() < trimmed.len() {
            updated.push_str(trimmed[..trimmed.len() - without_token.len()].trim_end());
            updated.push(' ');
        }
        updated.push_str(new);
        updated.push_str(ending);
    }
    Ok(updated)
}

/// Applies a pending-task text edit (`op`, e.g. a closure over [`edit_task`]) to the file at
/// `path` with no running task, atomically rewriting it on success (T3.1): the no-engine
/// fallback of `patok tasks`. Nothing is written on a refusal, and a missing file reads as
/// [`TaskEditOutcome::NotFound`] and is not created, like [`remove_task`].
pub fn rewrite_pending<T>(
    path: &Path,
    op: impl FnOnce(&str) -> Result<(String, T), TaskEditOutcome>,
) -> io::Result<Result<T, TaskEditOutcome>> {
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Err(TaskEditOutcome::NotFound));
        }
        other => other?,
    };
    match op(&text) {
        Err(outcome) => Ok(Err(outcome)),
        Ok((updated, value)) => {
            write_atomic(path, &updated)?;
            Ok(Ok(value))
        }
    }
}

/// Direction of a [`move_task`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveDirection {
    Up,
    Down,
}

/// The result of a successful [`move_task`], [`indent_task`] or [`outdent_task`]: the rewritten text and the moved
/// task's new id.
#[derive(Debug, PartialEq, Eq)]
pub struct MovedTask {
    pub text: String,
    pub id: String,
}

/// Moves the pending task `id` one place up or down (T1.4) by swapping it with its neighbour.
/// The neighbour is the nearest numbered task line (see [`renumber_pending`]) above (`Up`) or
/// below (`Down`); headings, prose and malformed task lines in between are skipped and stay where
/// they are. The task is taken out and put back directly on the far side of the neighbour (just
/// before it for `Up`, just after it for `Down`), so it ends up on the neighbour's side of any
/// `## ` heading between them.
///
/// When the neighbour belongs to another group (a different major), the moved line takes over
/// the neighbour's `major.minor` digits and so joins the neighbour's group; [`renumber_pending`]
/// then makes all ids contiguous, shifting later groups down when the old group became empty. A
/// `## ` heading left without task lines by the move is pruned like `remove_text` does.
///
/// Refusals, checked in this order: the target's own state from [`find_pending`]; no neighbour in
/// that direction is [`TaskEditOutcome::Invalid`]; a checked neighbour is `Completed` and the
/// running one is `Running`; a target before the frozen boundary (the last checked or running
/// task, whose ids renumbering never touches) is `Completed` or `Running` after the boundary
/// task; a move across groups while the running task's group is the moved line's or the
/// neighbour's is `Running`. Swapping two pending tasks inside the running group, after the
/// running task, is allowed.
///
/// Every line that is not moved, renumbered or pruned stays byte-identical, CRLF included, and
/// an unterminated last line stays unterminated. The function never touches the file: the caller
/// reads and writes it under the task-file lock.
pub fn move_task(
    text: &str,
    id: &str,
    direction: MoveDirection,
    running: Option<&str>,
) -> Result<MovedTask, TaskEditOutcome> {
    let index = find_pending(text, id, running)?;
    // Work on a text whose last line is terminated, so no line is glued to the next one.
    let unterminated = !text.ends_with('\n');
    let mut ending = "\n";
    let mut work = text.to_string();
    if unterminated {
        let originals: Vec<&str> = text.split_inclusive('\n').collect();
        if originals.len() >= 2 {
            ending = line_line_ending(originals[originals.len() - 2]).1;
        }
        work.push_str(ending);
    }
    let lines: Vec<&str> = work.split_inclusive('\n').collect();
    let parsed: Vec<Option<Numbered>> = lines
        .iter()
        .map(|line| parse_numbered(line, running))
        .collect();
    let moved = parsed[index].as_ref().ok_or(TaskEditOutcome::Invalid)?;
    let neighbour_index = match direction {
        MoveDirection::Up => (0..index).rev().find(|&i| parsed[i].is_some()),
        MoveDirection::Down => (index + 1..lines.len()).find(|&i| parsed[i].is_some()),
    };
    let j = neighbour_index.ok_or(TaskEditOutcome::Invalid)?;
    let neighbour = parsed[j].as_ref().ok_or(TaskEditOutcome::Invalid)?;
    if neighbour.done {
        return Err(TaskEditOutcome::Completed);
    }
    if neighbour.id_is_running {
        return Err(TaskEditOutcome::Running);
    }
    let boundary = parsed
        .iter()
        .rposition(|n| n.as_ref().is_some_and(|n| n.done || n.id_is_running));
    if let Some(b) = boundary
        && index < b
    {
        let done = parsed[b].as_ref().is_some_and(|n| n.done);
        return Err(if done {
            TaskEditOutcome::Completed
        } else {
            TaskEditOutcome::Running
        });
    }
    let crossing = moved.major != neighbour.major;
    if crossing {
        let running_major = parsed
            .iter()
            .flatten()
            .find(|n| !n.done && n.id_is_running)
            .map(|n| n.major);
        if running_major.is_some_and(|m| m == moved.major || m == neighbour.major) {
            return Err(TaskEditOutcome::Running);
        }
    }

    let original = lines[index];
    let piece = if crossing {
        format!(
            "{}{}.{}{}",
            &original[..moved.start],
            neighbour.major,
            neighbour.minor,
            &original[moved.end..]
        )
    } else {
        original.to_string()
    };
    let mut deleted = vec![false; lines.len()];
    deleted[index] = true;
    prune_empty_headings(&lines, &mut deleted, |r| r.contains(&index));

    let mut built = String::with_capacity(work.len() + 8);
    let mut count = 0usize;
    let mut moved_out = 0usize;
    for (i, line) in lines.iter().enumerate() {
        if i == j && direction == MoveDirection::Up {
            moved_out = count;
            built.push_str(&piece);
            count += 1;
        }
        if !deleted[i] {
            built.push_str(line);
            count += 1;
        }
        if i == j && direction == MoveDirection::Down {
            moved_out = count;
            built.push_str(&piece);
            count += 1;
        }
    }
    let mut out = renumber_pending(&built, running);
    let new_id = out
        .split_inclusive('\n')
        .nth(moved_out)
        .and_then(task::split_checkbox)
        .and_then(|(_, rest)| split_id(rest))
        .map(|(found, _, _)| found.to_string())
        .ok_or(TaskEditOutcome::Invalid)?;
    if unterminated && out.ends_with(ending) {
        out.truncate(out.len() - ending.len());
    }
    Ok(MovedTask {
        text: out,
        id: new_id,
    })
}

/// Indents the pending task `id` (T1.5): it moves to the end of the previous group and takes
/// that group's number with the next sequence. The previous group is the nearest group above the
/// task's own: walking up over numbered task lines, the first one with a different major is the
/// group's last task `p`. So the first task of a group joins the group right before it, and a
/// later task of a group leaves its siblings behind and joins that same previous group.
///
/// The task is taken out and put back directly after `p`; headings, prose and blank lines in
/// between stay where they are, so the task lands above the `## ` heading of its old group. A
/// `## ` heading left without task lines is pruned like `remove_text` does.
/// [`renumber_pending`] then makes all ids contiguous, shifting later groups down.
///
/// Refusals, checked in this order: the target's own state from [`find_pending`]; no previous
/// group (the task is in the first group, or alone) is [`TaskEditOutcome::Invalid`]; a previous
/// group whose numbered task lines are all checked is `Completed`, because a completed group is
/// closed and groupwise review and the open-group record must not see new work appear in it; a
/// checked or running task after `p` (a target before the frozen boundary, or a sibling the task
/// would jump over) is `Completed` or `Running`; the running task's group being the task's or
/// `p`'s is `Running`. Joining a group that still has a pending task is allowed, even when it
/// ends in a checked task.
///
/// Every line that is not moved, renumbered or pruned stays byte-identical, CRLF included, and
/// an unterminated last line stays unterminated. The function never touches the file: the caller
/// reads and writes it under the task-file lock.
pub fn indent_task(
    text: &str,
    id: &str,
    running: Option<&str>,
) -> Result<MovedTask, TaskEditOutcome> {
    let index = find_pending(text, id, running)?;
    // Work on a text whose last line is terminated, so no line is glued to the next one.
    let unterminated = !text.ends_with('\n');
    let mut ending = "\n";
    let mut work = text.to_string();
    if unterminated {
        let originals: Vec<&str> = text.split_inclusive('\n').collect();
        if originals.len() >= 2 {
            ending = line_line_ending(originals[originals.len() - 2]).1;
        }
        work.push_str(ending);
    }
    let lines: Vec<&str> = work.split_inclusive('\n').collect();
    let parsed: Vec<Option<Numbered>> = lines
        .iter()
        .map(|line| parse_numbered(line, running))
        .collect();
    let moved = parsed[index].as_ref().ok_or(TaskEditOutcome::Invalid)?;
    let p = (0..index)
        .rev()
        .find(|&i| parsed[i].as_ref().is_some_and(|n| n.major != moved.major))
        .ok_or(TaskEditOutcome::Invalid)?;
    let prev = parsed[p].as_ref().ok_or(TaskEditOutcome::Invalid)?;
    // A completed group is closed: groupwise review and the open-group record must not see new work
    // appear in it.
    if parsed
        .iter()
        .flatten()
        .filter(|n| n.major == prev.major)
        .all(|n| n.done)
    {
        return Err(TaskEditOutcome::Completed);
    }
    let boundary = parsed
        .iter()
        .rposition(|n| n.as_ref().is_some_and(|n| n.done || n.id_is_running));
    if let Some(b) = boundary
        && b > p
    {
        let done = parsed[b].as_ref().is_some_and(|n| n.done);
        return Err(if done {
            TaskEditOutcome::Completed
        } else {
            TaskEditOutcome::Running
        });
    }
    let running_major = parsed
        .iter()
        .flatten()
        .find(|n| !n.done && n.id_is_running)
        .map(|n| n.major);
    if running_major.is_some_and(|m| m == moved.major || m == prev.major) {
        return Err(TaskEditOutcome::Running);
    }

    let original = lines[index];
    let piece = format!(
        "{}{}.{}{}",
        &original[..moved.start],
        prev.major,
        prev.minor.saturating_add(1),
        &original[moved.end..]
    );
    let mut deleted = vec![false; lines.len()];
    deleted[index] = true;
    prune_empty_headings(&lines, &mut deleted, |r| r.contains(&index));

    let mut built = String::with_capacity(work.len() + 8);
    let mut count = 0usize;
    let mut moved_out = 0usize;
    for (i, line) in lines.iter().enumerate() {
        if !deleted[i] {
            built.push_str(line);
            count += 1;
        }
        if i == p {
            moved_out = count;
            built.push_str(&piece);
            count += 1;
        }
    }
    let mut out = renumber_pending(&built, running);
    let new_id = out
        .split_inclusive('\n')
        .nth(moved_out)
        .and_then(task::split_checkbox)
        .and_then(|(_, rest)| split_id(rest))
        .map(|(found, _, _)| found.to_string())
        .ok_or(TaskEditOutcome::Invalid)?;
    if unterminated && out.ends_with(ending) {
        out.truncate(out.len() - ending.len());
    }
    Ok(MovedTask {
        text: out,
        id: new_id,
    })
}

/// Outdents the pending task `id` (T1.6): the task and the tasks after it in its group become a
/// new group directly after the old one. The task becomes that group's `.1`, its former later
/// siblings follow in order, and every later group number shifts up by one.
///
/// A group is the leading id number, so this is pure renumbering: every numbered task line from
/// the task onward gets its major plus one (the tail of the old group becomes the new group, each
/// later group moves up), then [`renumber_pending`] makes the ids contiguous, which numbers the
/// new group from `.1`. Lines never move: headings, prose and blank lines stay byte-identical,
/// the new group gets no `## ` heading of its own, and the heading of the next group stays in
/// front of that group.
///
/// Refusals, checked in this order: the target's own state from [`find_pending`]; the task being
/// the first of its group (the nearest numbered line above is missing or has another major) is
/// [`TaskEditOutcome::Invalid`], since there is nothing to split off; a checked or running task
/// after the target (a sibling in the tail or any later group, whose id would have to change) is
/// `Completed` or `Running`; the running task's group being the task's own is `Running`, because
/// that group would lose tasks; a major that would overflow is `Invalid`. Splitting a group after
/// a checked task, or outdenting from a group after the running task's, is allowed.
///
/// Every line that is not renumbered stays byte-identical, CRLF included, and an unterminated last
/// line stays unterminated. The function never touches the file: the caller reads and writes it
/// under the task-file lock.
pub fn outdent_task(
    text: &str,
    id: &str,
    running: Option<&str>,
) -> Result<MovedTask, TaskEditOutcome> {
    let index = find_pending(text, id, running)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let parsed: Vec<Option<Numbered>> = lines
        .iter()
        .map(|line| parse_numbered(line, running))
        .collect();
    let moved = parsed[index].as_ref().ok_or(TaskEditOutcome::Invalid)?;
    let above = parsed[..index].iter().rev().flatten().next();
    if above.is_none_or(|n| n.major != moved.major) {
        return Err(TaskEditOutcome::Invalid);
    }
    let boundary = parsed
        .iter()
        .rposition(|n| n.as_ref().is_some_and(|n| n.done || n.id_is_running));
    if let Some(b) = boundary
        && b > index
    {
        let done = parsed[b].as_ref().is_some_and(|n| n.done);
        return Err(if done {
            TaskEditOutcome::Completed
        } else {
            TaskEditOutcome::Running
        });
    }
    let running_major = parsed
        .iter()
        .flatten()
        .find(|n| !n.done && n.id_is_running)
        .map(|n| n.major);
    if running_major == Some(moved.major) {
        return Err(TaskEditOutcome::Running);
    }

    let mut shifted = String::with_capacity(text.len() + 8);
    for (i, line) in lines.iter().enumerate() {
        match parsed[i].as_ref().filter(|_| i >= index) {
            Some(n) => {
                let major = n.major.checked_add(1).ok_or(TaskEditOutcome::Invalid)?;
                shifted.push_str(&line[..n.start]);
                shifted.push_str(&format!("{major}.{}", n.minor));
                shifted.push_str(&line[n.end..]);
            }
            None => shifted.push_str(line),
        }
    }
    let out = renumber_pending(&shifted, running);
    let new_id = out
        .split_inclusive('\n')
        .nth(index)
        .and_then(task::split_checkbox)
        .and_then(|(_, rest)| split_id(rest))
        .map(|(found, _, _)| found.to_string())
        .ok_or(TaskEditOutcome::Invalid)?;
    Ok(MovedTask {
        text: out,
        id: new_id,
    })
}

/// A well-formed numbered task line: where its id digits sit and what they say.
struct Numbered {
    done: bool,
    /// Byte range of the `major.minor` digits inside the line; a letter prefix (`T`, `H`, `D` or `R`)
    /// lies before `start` and is kept as found.
    start: usize,
    end: usize,
    id_is_running: bool,
    major: u64,
    minor: u64,
}

fn parse_numbered(line: &str, running: Option<&str>) -> Option<Numbered> {
    let (done, rest) = task::split_checkbox(line)?;
    let (id, _, _) = split_id(rest)?;
    let letter = id.chars().next().filter(|c| !c.is_ascii_digit());
    let digits = if letter.is_some() { &id[1..] } else { id };
    let (major, minor) = digits.split_once('.')?;
    // Ids whose digits overflow `u64` are invisible to the numbering.
    let major = major.parse().ok()?;
    let minor = minor.parse().ok()?;
    let id_start = line.len() - rest.len();
    let start = id_start + usize::from(letter.is_some());
    Some(Numbered {
        done,
        start,
        end: id_start + id.len(),
        id_is_running: running == Some(id),
        major,
        minor,
    })
}

/// Re-sequences the pending task ids so they are contiguous after the last done or running
/// task (T1.1). Callers (T1.3-T1.6) reorder or delete lines, or set a line's major (indent takes
/// the previous group's major; outdent shifts later majors up first), then call this to make the
/// ids contiguous again. Majors are shifted by rewriting the id digits.
///
/// Rules:
/// - A numbered task line is one with a checkbox and a well-formed id whose digits fit `u64`.
///   Every other line (headings, prose, blank lines, `- [X]` lines, malformed task lines) stays
///   byte-identical and is invisible to the numbering.
/// - Frozen boundary: the last numbered line that is checked or whose id equals `running`, and
///   every line before it, is never touched, even pending lines ahead of a done one. Done and
///   running ids are referenced by history, the open-group record and reconcile, which match by
///   id.
/// - Pending numbered lines after the boundary form group runs: maximal sequences of
///   consecutive pending lines (non-task lines between them do not count) sharing the same
///   original major. The first run continues the boundary task's group (minors from 1 + the
///   highest frozen minor of that major) when its original major equals the boundary's major, so
///   the running task's group keeps its number; otherwise it gets 1 + the highest frozen major,
///   with minors from 1. Each later run gets the previous run's major + 1, minors from 1.
/// - With no frozen task at all, the first run keeps its own original major (a file whose old
///   groups were pruned is not renumbered down to 1), minors from 1.
/// - Only the `major.minor` digits change; the letter prefix, indentation, checkbox, progress
///   token, description and line ending are kept. Lines whose number is unchanged are copied
///   verbatim, so contiguous text comes back identical.
/// - Duplicate pending ids are numbered one after the other, which leaves them distinct.
pub fn renumber_pending(text: &str, running: Option<&str>) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let parsed: Vec<Option<Numbered>> = lines
        .iter()
        .map(|line| parse_numbered(line, running))
        .collect();
    let boundary = parsed
        .iter()
        .rposition(|n| n.as_ref().is_some_and(|n| n.done || n.id_is_running));

    let mut anchor: Option<(u64, u64)> = None; // (major, next minor)
    let mut next_group: Option<u64> = None;
    if let Some(b) = boundary {
        let frozen = || parsed[..=b].iter().flatten();
        let anchor_major = parsed[b].as_ref().map_or(0, |n| n.major);
        let next_minor = frozen()
            .filter(|n| n.major == anchor_major)
            .map(|n| n.minor)
            .max()
            .map_or(1, |m| m.saturating_add(1));
        anchor = Some((anchor_major, next_minor));
        next_group = Some(
            frozen()
                .map(|n| n.major)
                .max()
                .map_or(1, |m| m.saturating_add(1)),
        );
    }

    let mut out = String::with_capacity(text.len());
    let start = boundary.map_or(0, |b| b + 1);
    for line in &lines[..start] {
        out.push_str(line);
    }
    let mut run_original: Option<u64> = None;
    let mut run_major = 0u64;
    let mut run_minor = 0u64;
    let mut first_run = true;
    for (i, line) in lines.iter().enumerate().skip(start) {
        let Some(n) = parsed[i].as_ref() else {
            out.push_str(line);
            continue;
        };
        if run_original != Some(n.major) {
            run_original = Some(n.major);
            if first_run {
                (run_major, run_minor) = match (anchor, next_group) {
                    (Some((am, next_minor)), Some(group)) => {
                        if n.major == am {
                            (am, next_minor)
                        } else {
                            (group, 1)
                        }
                    }
                    _ => (n.major, 1),
                };
                first_run = false;
            } else {
                run_major = run_major.saturating_add(1);
                run_minor = 1;
            }
        } else {
            run_minor = run_minor.saturating_add(1);
        }
        if (run_major, run_minor) == (n.major, n.minor) {
            out.push_str(line);
        } else {
            out.push_str(&line[..n.start]);
            out.push_str(&format!("{run_major}.{run_minor}"));
            out.push_str(&line[n.end..]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn fix_tasks_land_after_the_groups_last_task() {
        let text = "- [ ] T3.1: a\n- [x] T3.4: b\n  - [ ] a sub-item\n  detail\n\n## Next\n- [ ] T4.1: c\n";
        let reviewed = task::parse(text).remove(0);
        let (updated, ids) = insert_fix_tasks(text, &reviewed, &["x".into(), "y".into()]).unwrap();
        assert_eq!(ids, ["R3.5", "R3.6"]);
        assert_eq!(
            updated,
            "- [ ] T3.1: a\n- [x] T3.4: b\n  - [ ] a sub-item\n  detail\n- [ ] R3.5: x\n- [ ] R3.6: y\n\n## Next\n- [ ] T4.1: c\n"
        );
    }

    #[test]
    fn fix_tasks_keep_line_endings_and_handle_an_unterminated_last_line() {
        let text = "- [ ] T1.1: a\r\n- [ ] T1.2: b";
        let reviewed = task::parse(text).remove(1);
        let (updated, _) = insert_fix_tasks(text, &reviewed, &["x".into()]).unwrap();
        assert_eq!(
            updated,
            "- [ ] T1.1: a\r\n- [ ] T1.2: b\r\n- [ ] R1.3: x\r\n"
        );
        let gone = task::parse("- [ ] T9.1: gone\n").remove(0);
        assert_eq!(insert_fix_tasks(text, &gone, &["x".into()]), None);
    }

    use super::*;

    const BASE: &str = "# T\n- [x] T1.1: a\n- [ ] T1.2: b\n";

    #[test]
    fn validate_append_counts_new_tasks() {
        let after = format!("{BASE}\n## More\n- [ ] T2.1: c\n- [ ] T2.2: d\n");
        assert_eq!(validate_append(BASE, &after), Ok(2));
        assert_eq!(validate_append(BASE, BASE), Ok(0));
        assert_eq!(validate_append("", "- [ ] T1.1: a\n"), Ok(1));
    }

    #[test]
    fn validate_append_ids_returns_the_appended_ids_in_file_order() {
        let after = format!("{BASE}\n## More\n- [ ] T2.1: c\n- [ ] T2.2: d\n");
        assert_eq!(
            validate_append_ids(BASE, &after),
            Ok(vec!["T2.1".to_string(), "T2.2".to_string()])
        );
        assert_eq!(validate_append_ids(BASE, BASE), Ok(vec![]));
        assert!(validate_append_ids(BASE, &format!("{BASE}- [ ] H2.1: h\n")).is_err());
    }

    #[test]
    fn validate_accepts_existing_h_and_d_lines_but_only_t_appends() {
        let with_origins = "# T\n- [x] H1.1: a\n- [ ] D1.2: b\n";
        assert_eq!(validate_append(with_origins, with_origins), Ok(0));
        let after = format!("{with_origins}- [ ] T1.1: c\n");
        assert_eq!(validate_append(with_origins, &after), Ok(1));
    }

    #[test]
    fn validate_append_rejects_violations() {
        let edited = BASE.replace("[ ] T1.2", "[x] T1.2");
        assert!(validate_append(BASE, &edited).is_err());
        assert!(validate_append(BASE, &format!("{BASE}- [x] T2.1: c\n")).is_err());
        assert!(validate_append(BASE, &format!("{BASE}- [ ] T1.2: dup\n")).is_err());
        assert!(validate_append(BASE, &format!("{BASE}- [ ] T2.1: a\n- [ ] T2.1: b\n")).is_err());
        assert!(validate_append(BASE, &format!("{BASE}- [ ] no id\n")).is_err());
        assert!(validate_append("# T\n- [ ] T1.1: a", "# T\n- [ ] T1.1: a more\n").is_err());
        // Appended lines must be T tasks.
        for line in [
            "- [ ] H2.1: human\n",
            "- [ ] D2.1: discovery\n",
            "- [ ] 2.1: bare number\n",
        ] {
            let err = validate_append(BASE, &format!("{BASE}{line}")).unwrap_err();
            assert!(err.contains("T-prefixed"), "{line}: {err}");
        }
    }

    #[test]
    fn validate_discovery_append_accepts_only_d_tasks() {
        let base = "# T\n- [x] T1.1: a\n- [ ] D1.2: b\n";
        let after = format!("{base}- [ ] D2.1: c\n- [ ] D3.1: d\n");
        assert_eq!(
            validate_discovery_append_ids(base, &after),
            Ok(vec!["D2.1".to_string(), "D3.1".to_string()])
        );
        assert_eq!(validate_discovery_append_ids(base, base), Ok(vec![]));
        // Appended T, H and bare-number IDs are violations.
        for line in [
            "- [ ] T2.1: planner\n",
            "- [ ] H2.1: human\n",
            "- [ ] 2.1: bare number\n",
        ] {
            let err = validate_discovery_append_ids(base, &format!("{base}{line}")).unwrap_err();
            assert!(err.contains("D-prefixed"), "{line}: {err}");
        }
        let dup = format!("{base}- [ ] D2.1: c\n- [ ] D2.1: d\n");
        assert!(validate_discovery_append_ids(base, &dup).is_err());
        let checked = format!("{base}- [x] D2.1: c\n");
        assert!(validate_discovery_append_ids(base, &checked).is_err());
        let edited = base.replace("[ ] D1.2", "[x] D1.2");
        assert!(validate_discovery_append_ids(base, &edited).is_err());
    }

    /// T2.1: discovery `D` appends are not group-checked, so a skipped
    /// number stays valid there.
    #[test]
    fn validate_discovery_append_skips_the_group_check() {
        let base = "# T\n- [x] T1.1: a\n- [ ] D1.2: b\n";
        let after = format!("{base}- [ ] D2.1: c\n- [ ] D9.1: d\n");
        assert_eq!(
            validate_discovery_append_ids(base, &after),
            Ok(vec!["D2.1".to_string(), "D9.1".to_string()])
        );
    }

    /// T2.1: an appended task may join the last group, even a fully done one
    /// (whether it should is the prompt's call, not the validator's).
    #[test]
    fn validate_append_accepts_joining_the_last_group() {
        let after = format!("{BASE}- [ ] T1.3: c\n");
        assert_eq!(
            validate_append_ids(BASE, &after),
            Ok(vec!["T1.3".to_string()])
        );
        let done = "# T\n- [x] T1.1: a\n- [x] T2.1: b\n";
        let after = format!("{done}- [ ] T2.2: c\n");
        assert_eq!(
            validate_append_ids(done, &after),
            Ok(vec!["T2.2".to_string()])
        );
    }

    /// T2.1: an appended task may open the next group number, and the
    /// baseline advances past each accepted task, so one run can open
    /// several groups in a row.
    #[test]
    fn validate_append_accepts_opening_a_new_group() {
        let after = format!("{BASE}- [ ] T2.1: c\n- [ ] T2.2: d\n");
        assert_eq!(validate_append(BASE, &after), Ok(2));
        let after = format!("{BASE}- [ ] T1.3: c\n- [ ] T2.1: d\n- [ ] T3.1: e\n");
        assert_eq!(validate_append(BASE, &after), Ok(3));
        // Initial queue creation from an empty file.
        assert_eq!(
            validate_append_ids("", "- [ ] T1.1: a\n- [ ] T2.1: b\n"),
            Ok(vec!["T1.1".to_string(), "T2.1".to_string()])
        );
        // Only `H` lines do not count as groups: with `D5.1` in the file the
        // next group is 6, and reusing an older number is rejected.
        let other = "# T\n- [x] H1.1: a\n- [ ] D5.1: b\n";
        let after = format!("{other}- [ ] T6.1: c\n");
        assert_eq!(
            validate_append_ids(other, &after),
            Ok(vec!["T6.1".to_string()])
        );
        let after = format!("{other}- [ ] T1.1: c\n");
        let err = validate_append_ids(other, &after).unwrap_err();
        assert!(err.contains("reused"), "{err}");
    }

    /// T2.1: an appended task reusing an older group number rejects the run.
    #[test]
    fn validate_append_rejects_reusing_an_older_group() {
        let base = "# T\n- [x] T1.1: a\n- [x] T2.1: b\n- [ ] T3.1: c\n";
        let after = format!("{base}- [ ] T2.2: d\n");
        assert_eq!(
            validate_append_ids(base, &after),
            Err("the planner reused an older task group number: T2.2 (join group 3 or open group 4)"
                .to_string())
        );
        // Once the run opened group 2, group 1 is an older group.
        let after = format!("{BASE}- [ ] T2.1: c\n- [ ] T1.3: d\n");
        let err = validate_append_ids(BASE, &after).unwrap_err();
        assert!(err.contains("reused"), "{err}");
    }

    /// T2.1: an appended task skipping a group number rejects the run.
    #[test]
    fn validate_append_rejects_skipping_a_group_number() {
        let after = format!("{BASE}- [ ] T3.1: c\n");
        assert_eq!(
            validate_append_ids(BASE, &after),
            Err(
                "the planner skipped a task group number: T3.1 (join group 1 or open group 2)"
                    .to_string()
            )
        );
        assert_eq!(
            validate_append_ids("", "- [ ] T2.1: a\n"),
            Err("the planner skipped a task group number: T2.1 (open group 1)".to_string())
        );
        let err = validate_append_ids("", "- [ ] T0.1: a\n").unwrap_err();
        assert!(err.contains("reused"), "{err}");
    }

    /// T2.1: injected lines raise the highest group number, while the group
    /// the planner was shown stays joinable.
    #[test]
    fn validate_append_group_check_counts_injected_lines() {
        let before = "# T\n- [ ] T1.1: a\n";
        let injected = "- [ ] T2.1: injected\n";
        let chunks = [injected.to_string()];
        for (line, id) in [
            ("- [ ] T3.1: next\n", "T3.1"),
            ("- [ ] T1.2: joins the shown group\n", "T1.2"),
            ("- [ ] T2.2: joins the injected group\n", "T2.2"),
        ] {
            let after = format!("{before}{injected}{line}");
            assert_eq!(
                validate_append_ignoring(before, &after, &chunks),
                Ok(vec![id.to_string()])
            );
        }
        let after = format!("{before}{injected}- [ ] T4.1: skip\n");
        let err = validate_append_ignoring(before, &after, &chunks).unwrap_err();
        assert!(err.contains("skipped"), "{err}");
    }

    #[test]
    fn reconcile_follows_the_file_but_protects_done_and_running_tasks() {
        let memory = task::parse("- [x] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n- [ ] T1.4: d\n");
        let file =
            task::parse("- [ ] T1.1: edited\n- [ ] T1.2: b2\n\n- [ ] T1.4: d\n- [ ] T1.5: e\n");
        let out = reconcile(&memory, file, Some("T1.4"));
        let view: Vec<_> = out
            .iter()
            .map(|t| (t.id.as_str(), t.done, t.description.as_str(), t.line))
            .collect();
        assert_eq!(
            view,
            [
                ("T1.1", true, "a", 1),
                ("T1.2", false, "b2", 2),
                ("T1.4", false, "d", 4),
                ("T1.5", false, "e", 5),
            ]
        );
        // The running task survives removal from the file.
        let out = reconcile(&memory, task::parse("- [ ] T1.2: b\n"), Some("T1.3"));
        let ids: Vec<_> = out.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["T1.1", "T1.2", "T1.3"]);
    }

    #[test]
    fn read_or_create_adds_a_header_only_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        assert_eq!(read_or_create(&path).unwrap(), "# Tasks\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Tasks\n");
        std::fs::write(&path, "# Mine\n").unwrap();
        assert_eq!(read_or_create(&path).unwrap(), "# Mine\n");
    }

    #[test]
    fn write_progress_inserts_the_token_and_optionally_ticks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(&path, "# T\n- [ ] T1.1: do it\n- [ ] T1.2: later\n").unwrap();
        let tasks = load(&path).unwrap();
        // Without ticking: the token lands between the ID's colon and the text.
        assert!(write_progress(&path, &tasks[0], "[RP.BA]", false).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\n- [ ] T1.1: [RP.BA] do it\n- [ ] T1.2: later\n"
        );
        // With ticking, on the freshly reloaded task.
        let tasks = load(&path).unwrap();
        assert!(write_progress(&path, &tasks[0], "[RP.BA!]", true).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\n- [x] T1.1: [RP.BA!] do it\n- [ ] T1.2: later\n"
        );
        // An existing token is replaced, not piled up.
        let tasks = load(&path).unwrap();
        assert!(write_progress(&path, &tasks[1], "[-.-B-]", true).unwrap());
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("- [x] T1.2: [-.-B-] later")
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn write_progress_is_a_no_op_without_a_matching_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(&path, "# T\n- [x] T1.1: done\n").unwrap();
        let tasks = load(&path).unwrap();
        // The only line is already checked: nothing is written.
        assert!(!write_progress(&path, &tasks[0], "[RP.BA]", true).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\n- [x] T1.1: done\n"
        );
        // A line shifted but still findable by ID is updated where it is now.
        std::fs::write(&path, "# T\nextra\n- [ ] T1.1: done\n").unwrap();
        let tasks = load(&path).unwrap();
        assert!(write_progress(&path, &tasks[0], "[--.B-]", true).unwrap());
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("- [x] T1.1: [--.B-] done")
        );
    }

    #[test]
    fn mark_done_rewrites_file_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(&path, "# T\n- [ ] T1.1: do it\n").unwrap();
        let tasks = load(&path).unwrap();
        assert!(mark_done(&path, &tasks[0]).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\n- [x] T1.1: do it\n"
        );
        assert!(!mark_done(&path, &tasks[0]).unwrap());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn cleanup_keeps_only_the_newest_five_completed_lines() {
        let text = "# T\n- [x] T1.1: a\n- [x] T1.2: b\n- [x] T2.1: c\n- [x] T2.2: d\n\
                    - [x] T3.1: e\n- [x] T3.2: f\n- [x] T3.3: g\n- [ ] T4.1: pending\n";
        assert_eq!(
            cleanup_text(text),
            Some(
                "# T\n- [x] T2.1: c\n- [x] T2.2: d\n- [x] T3.1: e\n- [x] T3.2: f\n\
                  - [x] T3.3: g\n- [ ] T4.1: pending\n"
                    .to_string()
            )
        );
    }

    #[test]
    fn cleanup_keeps_completed_siblings_of_an_unchecked_task() {
        // Group 1 is unfinished (T1.2 unchecked), so its old completed line
        // T1.1 stays; the finished group 2, outside the newest five, goes.
        let text = "- [x] T1.1: a\n- [ ] T1.2: b\n- [x] T2.1: c\n- [x] T2.2: d\n\
                    - [x] T3.1: e\n- [x] T3.2: f\n- [x] T3.3: g\n- [x] T3.4: h\n\
                    - [x] T3.5: i\n- [ ] T4.1: pending\n";
        assert_eq!(
            cleanup_text(text),
            Some(
                "- [x] T1.1: a\n- [ ] T1.2: b\n- [x] T3.1: e\n- [x] T3.2: f\n\
                  - [x] T3.3: g\n- [x] T3.4: h\n- [x] T3.5: i\n- [ ] T4.1: pending\n"
                    .to_string()
            )
        );
    }

    #[test]
    fn cleanup_keeps_the_last_group_even_when_fully_completed() {
        // Eight checked lines: the oldest three of group 1 go, group 2 is
        // last and stays however finished it is.
        let text = "- [x] T1.1: a\n- [x] T1.2: b\n- [x] T1.3: c\n- [x] T1.4: d\n\
                    - [x] T1.5: e\n- [x] T1.6: f\n- [x] T1.7: g\n- [x] T2.1: h\n";
        assert_eq!(
            cleanup_text(text),
            Some(
                "- [x] T1.4: d\n- [x] T1.5: e\n- [x] T1.6: f\n- [x] T1.7: g\n\
                  - [x] T2.1: h\n"
                    .to_string()
            )
        );
    }

    #[test]
    fn cleanup_leaves_an_all_pending_list_unchanged() {
        assert_eq!(cleanup_text("- [ ] T1.1: a\n- [ ] T1.2: b\n"), None);
        // A finished single group is the last group: nothing to prune.
        assert_eq!(cleanup_text("- [x] T1.1: a\n"), None);
    }

    #[test]
    fn cleanup_handles_empty_and_missing_files() {
        assert_eq!(cleanup_text(""), None);
        assert_eq!(cleanup_text("# Tasks\n"), None);
        // A missing file is a no-op and is not created.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        assert!(!cleanup_completed(&path).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn cleanup_keeps_every_kept_line_byte_identical() {
        // Mixed CRLF and LF, an indented H line, prose with trailing spaces,
        // a progress token and no trailing newline on the final line.
        let text = "# T\r\n- [x] T1.1: a\r\n- [x] T1.2: b\r\n- [x] T1.3: c\n\
                    - [x] T1.4: d\n- [x] T1.5: e\n- [x] T1.6: [--.B-] f\n  - [x] H1.7: g\r\n\
                    prose  \n- [x] T2.1: last";
        let expected = "# T\r\n- [x] T1.4: d\n- [x] T1.5: e\n- [x] T1.6: [--.B-] f\n  \
                        - [x] H1.7: g\r\nprose  \n- [x] T2.1: last";
        let cleaned = cleanup_text(text).unwrap();
        assert_eq!(cleaned, expected);
        // Every kept line, its \r included, survives verbatim.
        for kept in [
            "# T\r\n",
            "- [x] T1.6: [--.B-] f\n",
            "  - [x] H1.7: g\r\n",
            "prose  \n",
            "- [x] T2.1: last",
        ] {
            assert!(cleaned.contains(kept), "missing verbatim {kept:?}");
        }
    }

    #[test]
    fn cleanup_removes_a_heading_whose_section_had_only_pruned_tasks() {
        // Group 1 is finished, outside the newest five and not last: all its
        // lines go, so `## Old` loses its section and goes with them. `## Mid`
        // keeps its five checked lines and stays.
        let text = "## Old\n- [x] T1.1: a\n- [x] T1.2: b\n- [x] T1.3: c\n\
                    ## Mid\n- [x] T2.1: d\n- [x] T2.2: e\n- [x] T2.3: f\n\
                    - [x] T2.4: g\n- [x] T2.5: h\n- [ ] T3.1: last\n";
        assert_eq!(
            cleanup_text(text),
            Some(
                "## Mid\n- [x] T2.1: d\n- [x] T2.2: e\n- [x] T2.3: f\n\
                  - [x] T2.4: g\n- [x] T2.5: h\n- [ ] T3.1: last\n"
                    .to_string()
            )
        );
    }

    #[test]
    fn cleanup_removes_a_heading_already_over_an_empty_section() {
        // A heading with no task lines at all, empty even before the cleanup.
        assert_eq!(
            cleanup_text("## Empty\n## Next\n- [ ] T1.1: a\n"),
            Some("## Next\n- [ ] T1.1: a\n".to_string())
        );
        // Prose does not count as a task line: the heading goes, prose stays.
        assert_eq!(
            cleanup_text("## Notes\nprose only\n## Real\n- [ ] T1.1: a\n"),
            Some("prose only\n## Real\n- [ ] T1.1: a\n".to_string())
        );
        // A file that is only a heading becomes empty; a single-hash title
        // is not a heading and keeps the file as it was.
        assert_eq!(cleanup_text("## Tasks\n"), Some("".to_string()));
        assert_eq!(cleanup_text("# Tasks\n"), None);
    }

    #[test]
    fn cleanup_keeps_last_group_and_unfinished_group_headings() {
        // The last group is fully completed but never pruned: heading stays.
        assert_eq!(cleanup_text("## Last\n- [x] T1.1: only\n"), None);
        // An unfinished group keeps its checked line: heading stays.
        assert_eq!(cleanup_text("## Wip\n- [x] T1.1: a\n- [ ] T1.2: b\n"), None);
    }

    #[test]
    fn cleanup_leaves_a_file_with_headings_and_nothing_removable_unchanged() {
        // Every section holds a pending task: no heading is removable and
        // nothing is prunable, so no rewrite happens at all.
        assert_eq!(
            cleanup_text("# T\n## A\n- [ ] T1.1: a\n## B\n- [ ] T1.2: b\n"),
            None
        );
    }

    #[test]
    fn cleanup_collapses_blank_lines_around_a_removed_heading() {
        // The blank line before the removed `## Gone` section is kept, the
        // one that would double it after the cut goes; the blank run around
        // plain task pruning elsewhere is untouched by this rule.
        let text = "A\n\n## Gone\n- [x] T1.1: a\n- [x] T1.2: b\n- [x] T1.3: c\n\n\
                    ## Kept\n- [x] T2.1: d\n- [x] T2.2: e\n- [x] T2.3: f\n\
                    - [x] T2.4: g\n- [x] T2.5: h\n- [ ] T3.1: last\n";
        assert_eq!(
            cleanup_text(text),
            Some(
                "A\n\n## Kept\n- [x] T2.1: d\n- [x] T2.2: e\n- [x] T2.3: f\n\
                  - [x] T2.4: g\n- [x] T2.5: h\n- [ ] T3.1: last\n"
                    .to_string()
            )
        );
    }

    #[test]
    fn cleanup_keeps_every_kept_line_byte_identical_with_headings() {
        // A removed heading between blanks, a surviving CRLF heading,
        // trailing-space prose and no trailing newline on the final line.
        let text = "A\n\n## Gone\n- [x] T1.1: a\n- [x] T1.2: b\n- [x] T1.3: c\n\n\
                    ## X\r\n- [x] T2.1: d\n- [x] T2.2: e\n- [x] T2.3: f\n\
                    - [x] T2.4: g\n- [x] T2.5: h\nprose  \n- [ ] T4.1: last";
        let expected = "A\n\n## X\r\n- [x] T2.1: d\n- [x] T2.2: e\n- [x] T2.3: f\n\
                        - [x] T2.4: g\n- [x] T2.5: h\nprose  \n- [ ] T4.1: last";
        let cleaned = cleanup_text(text).unwrap();
        assert_eq!(cleaned, expected);
        // Every kept line, its `\r` included, survives verbatim.
        for kept in [
            "A\n",
            "\n",
            "## X\r\n",
            "- [x] T2.5: h\n",
            "prose  \n",
            "- [ ] T4.1: last",
        ] {
            assert!(cleaned.contains(kept), "missing verbatim {kept:?}");
        }
    }

    #[test]
    fn cleanup_completed_rewrites_once_and_then_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(
            &path,
            "- [x] T1.1: a\n- [x] T1.2: b\n- [x] T1.3: c\n- [x] T1.4: d\n- [x] T1.5: e\n\
              - [x] T1.6: f\n- [x] T1.7: g\n- [ ] T2.1: pending\n",
        )
        .unwrap();
        assert!(cleanup_completed(&path).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "- [x] T1.3: c\n- [x] T1.4: d\n- [x] T1.5: e\n- [x] T1.6: f\n- [x] T1.7: g\n\
              - [ ] T2.1: pending\n"
        );
        // No temporary file left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        // The cleaned file has nothing prunable left.
        assert!(!cleanup_completed(&path).unwrap());
    }

    /// T76.1 (moved from patok-tui for T77.1): the append lands verbatim after
    /// a file that ends with a newline, leaving every existing byte identical.
    #[test]
    fn append_line_appends_verbatim_after_a_trailing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(&path, "# Tasks\n- [ ] T1.1: first\n").unwrap();
        let chunk = append_line(&path, "- [ ] T2.1: second").unwrap();
        assert_eq!(chunk, "- [ ] T2.1: second\n");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# Tasks\n- [ ] T1.1: first\n- [ ] T2.1: second\n"
        );
    }

    /// A file without a trailing newline gets the separating newline, so the
    /// appended text never joins the last existing line; the returned chunk
    /// carries that separator so the engine's accounting matches the file.
    #[test]
    fn append_line_separates_from_a_file_without_a_trailing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(&path, "- [ ] T1.1: first").unwrap();
        let chunk = append_line(&path, "- [ ] T2.1: second").unwrap();
        assert_eq!(chunk, "\n- [ ] T2.1: second\n");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "- [ ] T1.1: first\n- [ ] T2.1: second\n"
        );
    }

    /// A missing or empty file is created, with the line as its whole content
    /// and no leading blank line.
    #[test]
    fn append_line_creates_a_missing_or_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("TASKS.md");
        append_line(&missing, "- [ ] T1.1: first").unwrap();
        assert_eq!(
            std::fs::read_to_string(&missing).unwrap(),
            "- [ ] T1.1: first\n"
        );

        std::fs::write(&missing, "").unwrap();
        append_line(&missing, "- [ ] T2.1: second").unwrap();
        assert_eq!(
            std::fs::read_to_string(&missing).unwrap(),
            "- [ ] T2.1: second\n"
        );
    }

    /// The text lands exactly as given -- no `- [ ]` prefix added, no
    /// trimming, multi-line text kept as it is.
    #[test]
    fn append_line_writes_the_text_exactly_as_given() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        let text = "  - [ ] T9.1: keep my spaces  ";
        append_line(&path, text).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "  - [ ] T9.1: keep my spaces  \n"
        );
    }

    /// T77.1: plain text gains the checkbox and a fresh id, one past the
    /// highest group number in the file (`T`, `R` and `D` count); an empty
    /// or prose-only file starts at 1.
    #[test]
    fn normalize_injected_adds_checkbox_and_fresh_id_to_plain_text() {
        assert_eq!(
            normalize_injected("fix the login flow", "# T\n- [x] T1.1: a\n"),
            "- [ ] T2.1: fix the login flow"
        );
        assert_eq!(
            normalize_injected("first thing ever", ""),
            "- [ ] T1.1: first thing ever"
        );
        assert_eq!(
            normalize_injected("only prose around", "# Tasks\n\nSome prose.\n"),
            "- [ ] T1.1: only prose around"
        );
    }

    /// T77.1: a text that already has the checkbox gains only the id.
    #[test]
    fn normalize_injected_adds_only_the_id_to_a_checkbox_text() {
        assert_eq!(
            normalize_injected("- [ ] fix the login flow", "# T\n- [x] T1.1: a\n"),
            "- [ ] T2.1: fix the login flow"
        );
    }

    /// T77.1: a text that already carries both the checkbox and a
    /// `T`-prefixed id is left as it is -- even when its number equals or
    /// exceeds the file's highest, and whatever the file holds; nothing is
    /// reused or rewritten.
    #[test]
    fn normalize_injected_keeps_a_fully_formatted_line_as_is() {
        let file = "# T\n- [x] T3.1: a\n- [ ] T3.2: b\n";
        assert_eq!(
            normalize_injected("- [ ] T5.1: fix", file),
            "- [ ] T5.1: fix"
        );
        assert_eq!(
            normalize_injected("- [ ] T3.1: same as the highest", file),
            "- [ ] T3.1: same as the highest"
        );
        assert_eq!(
            normalize_injected("- [ ] T9.1: beyond the highest", file),
            "- [ ] T9.1: beyond the highest"
        );
        assert_eq!(file, "# T\n- [x] T3.1: a\n- [ ] T3.2: b\n");
    }

    /// T77.1: leading and trailing whitespace is trimmed before the checks,
    /// so an already-formatted line is not double-prefixed.
    #[test]
    fn normalize_injected_trims_whitespace_before_the_checks() {
        assert_eq!(
            normalize_injected("  fix it  ", "# T\n- [ ] T1.1: a\n"),
            "- [ ] T2.1: fix it"
        );
        assert_eq!(
            normalize_injected("  - [ ] T5.1: x  ", "# T\n- [ ] T1.1: a\n"),
            "- [ ] T5.1: x"
        );
        assert_eq!(
            normalize_injected(" - [ ] keep my spaces inside ", ""),
            "- [ ] T1.1: keep my spaces inside"
        );
    }

    /// T77.1: other text before the checkbox and the id makes the whole
    /// input description text, gaining a fresh id; a checked input still
    /// lands as an unchecked line.
    #[test]
    fn normalize_injected_treats_prefaced_text_as_description_and_unchecks() {
        assert_eq!(
            normalize_injected("note - [ ] T5.1: x", "# T\n- [x] T1.1: a\n"),
            "- [ ] T2.1: note - [ ] T5.1: x"
        );
        assert_eq!(
            normalize_injected(" - [x] T5.1: done ", "# T\n- [x] T1.1: a\n"),
            "- [ ] T5.1: done"
        );
        // A non-T id (D, H or bare) after the checkbox gains a fresh T id.
        assert_eq!(
            normalize_injected("- [ ] D2.1: x", "# T\n- [x] T1.1: a\n"),
            "- [ ] T2.1: D2.1: x"
        );
        // Plain text numbers past a `D` group too (T28.1).
        assert_eq!(
            normalize_injected("new text", "- [ ] D4.1: a\n"),
            "- [ ] T5.1: new text"
        );
    }

    /// T77.1: the scan counts the major numbers of well-formed `T`, `R` and
    /// `D` lines -- completed and pending alike -- ignoring prose, `H`,
    /// bare-numbered and malformed lines.
    #[test]
    fn next_task_number_scans_the_highest_t_line_completed_or_pending() {
        let mixed = "# T\n\
                     Some prose.\n\
                     - [x] T1.1: a\n\
                     - [ ] T1.2: b\n\
                     - [x] T4.1: c\n\
                     - [ ] T2.1: d\n\
                     - [x] H3.1: e\n\
                     - [ ] D7.1: f\n\
                     - [ ] 9.1: g\n\
                     - [ ] no id\n";
        assert_eq!(next_task_number(mixed), 8);
        assert_eq!(next_task_number(""), 1);
        assert_eq!(next_task_number("# Tasks\n\nSome prose.\n"), 1);
        assert_eq!(next_task_number("- [ ] D9.1: only discovery\n"), 10);
    }

    /// T1.1: a partly done last group is summarized with its tasks in file
    /// order; `H`, bare-numbered and malformed lines are ignored, `D` tasks
    /// count.
    #[test]
    fn last_group_of_a_partly_done_group() {
        let file = "# Tasks\n\
                    Some prose.\n\
                    - [x] T1.1: a\n\
                    - [x] T2.1: b\n\
                    - [ ] T2.2: c\n\
                    - [x] H9.1: d\n\
                    - [ ] D2.3: e\n\
                    - [ ] 9.1: f\n\
                    - [ ] no id\n";
        let group = last_group(file).unwrap();
        assert_eq!(group.number, 2);
        let ids: Vec<&str> = group.tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["T2.1", "T2.2", "D2.3"]);
        let done: Vec<bool> = group.tasks.iter().map(|t| t.done).collect();
        assert_eq!(done, [true, false, false]);
        assert_eq!(group.highest_minor, 3);
        assert_eq!(group.pending, 2);
    }

    /// T1.1: a fully done last group has no pending tasks.
    #[test]
    fn last_group_of_a_fully_done_group() {
        let group = last_group("- [x] T3.1: a\n- [x] T3.2: b\n").unwrap();
        assert_eq!(group.number, 3);
        assert_eq!(group.pending, 0);
        assert_eq!(group.highest_minor, 2);
    }

    /// T1.1: the last group is the highest number across headings, not the
    /// group of the file's last line.
    #[test]
    fn last_group_is_the_highest_number_across_headings() {
        let file = "## Group 1\n\
                    - [x] T4.1: a\n\
                    ## Group 2\n\
                    - [ ] T2.1: b\n\
                    - [ ] T4.3: c\n";
        let group = last_group(file).unwrap();
        assert_eq!(group.number, 4);
        let ids: Vec<&str> = group.tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["T4.1", "T4.3"]);
        assert_eq!(group.highest_minor, 3);
        assert_eq!(group.pending, 1);
    }

    /// T1.1: a file without well-formed numbered tasks has no last group;
    /// a lone `D` task does count (T28.1).
    #[test]
    fn last_group_is_none_without_t_tasks() {
        assert_eq!(last_group(""), None);
        assert_eq!(last_group("# Tasks\n\nSome prose.\n"), None);
        assert_eq!(last_group("- [x] H2.1: y\n"), None);
        assert_eq!(last_group("- [ ] D9.1: x\n").unwrap().number, 9);
    }

    #[test]
    fn rewrite_pending_writes_the_edit_and_reports_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        let edit = |t: &str, id: &str| edit_task(t, id, "b", None).map(|s| (s, ()));

        assert_eq!(
            rewrite_pending(&path, |t| edit(t, "T1.1")).unwrap(),
            Err(TaskEditOutcome::NotFound)
        );
        assert!(!path.exists());

        std::fs::write(&path, "- [ ] T1.1: a\n").unwrap();
        assert_eq!(
            rewrite_pending(&path, |t| edit(t, "T9.9")).unwrap(),
            Err(TaskEditOutcome::NotFound)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "- [ ] T1.1: a\n");

        assert_eq!(rewrite_pending(&path, |t| edit(t, "T1.1")).unwrap(), Ok(()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "- [ ] T1.1: b\n");
    }

    /// T77.1: `write_progress` is byte-exact -- a CRLF file keeps every `\r`
    /// on the untouched lines (and the target line keeps its own CRLF), and
    /// an appended non-target line survives verbatim.
    #[test]
    fn write_progress_preserves_line_endings_and_appended_lines_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(
            &path,
            "# T\r\n- [ ] T1.1: do it\r\n- [ ] T9.1: injected  \r\nlast line no newline",
        )
        .unwrap();
        let tasks = load(&path).unwrap();
        assert!(write_progress(&path, &tasks[0], "[RP.BA]", true).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\r\n- [x] T1.1: [RP.BA] do it\r\n- [ ] T9.1: injected  \r\nlast line no newline"
        );
    }

    /// T77.1: an unterminated last line as the target keeps its lack of a
    /// trailing newline.
    #[test]
    fn write_progress_keeps_an_unterminated_last_line_terminated_the_same_way() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(&path, "- [ ] T1.1: do it").unwrap();
        let tasks = load(&path).unwrap();
        assert!(write_progress(&path, &tasks[0], "[--.B!]", true).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "- [x] T1.1: [--.B!] do it"
        );
    }

    /// T77.1: a line injected during a session no longer fails the session's
    /// append validation, whatever its shape, and does not count as one of
    /// the session's tasks.
    #[test]
    fn validate_append_ignores_injected_chunks() {
        let before = "# T\n- [ ] T1.1: a\n";
        let injected = "- [ ] no valid id\n";
        let after = format!("{before}{injected}- [ ] T2.1: planned\n");
        // Without the accounting the malformed injected line rejects the run.
        assert!(validate_append_ids(before, &after).is_err());
        assert_eq!(
            validate_append_ignoring(before, &after, &[injected.into()]),
            Ok(vec!["T2.1".to_string()])
        );
        // An unmatched record (the line is part of `before`) is ignored.
        assert_eq!(
            validate_append_ignoring(before, before, &[injected.into()]),
            Ok(vec![])
        );
    }

    /// An injected chunk whose text equals an appended line filters one
    /// occurrence only -- an accepted, documented imprecision of the
    /// chunk-filter accounting.
    #[test]
    fn validate_append_filters_one_occurrence_per_injected_chunk() {
        let before = "# T\n- [ ] T1.1: a\n";
        let chunk = "- [ ] T2.1: same text\n";
        let after = format!("{before}{chunk}{chunk}");
        assert_eq!(
            validate_append_ignoring(before, &after, &[chunk.into()]),
            Ok(vec!["T2.1".to_string()])
        );
    }

    /// R28.2: a discovered group colliding with an injected line is
    /// renumbered past everything in the file, the later discovered groups
    /// shift with it to stay ascending, and `before` and the injected lines
    /// -- sitting both before and after the discovered lines -- stay
    /// byte-identical.
    #[test]
    fn renumber_colliding_discovered_moves_the_colliding_groups_past_the_file() {
        let before = "# T\n- [ ] T1.1: a\n";
        let early = "- [ ] T2.1: injected early\n";
        let late = "- [ ] T4.1: injected late\n";
        let after = format!(
            "{before}{early}- [ ] D2.1: d one\n- [ ] D2.2: d two\n{late}- [ ] D3.1: d three\n"
        );
        let (text, ids) =
            renumber_colliding_discovered(before, &after, &[early.into(), late.into()]).unwrap();
        // Highest major in the file is 4, so the mapping starts at 5:
        // group 2 collides with the injected T2.1, group 3 shifts along.
        assert_eq!(ids, ["D5.1", "D5.2", "D6.1"]);
        assert_eq!(
            text,
            format!(
                "{before}{early}- [ ] D5.1: d one\n- [ ] D5.2: d two\n{late}- [ ] D6.1: d three\n"
            )
        );
        assert!(text.starts_with(before));
        assert!(text.contains(early));
        assert!(text.contains(late));
    }

    /// R28.2: a discovered group below the collision keeps its number; only
    /// the colliding group and the ones after it move.
    #[test]
    fn renumber_colliding_discovered_keeps_groups_below_the_collision() {
        let before = "# T\n- [ ] T1.1: a\n";
        let injected = "- [ ] T3.1: injected\n";
        let after = format!("{before}- [ ] D2.1: d two\n{injected}- [ ] D3.1: d three\n");
        let (text, ids) =
            renumber_colliding_discovered(before, &after, &[injected.into()]).unwrap();
        assert_eq!(ids, ["D2.1", "D4.1"]);
        assert_eq!(
            text,
            format!("{before}- [ ] D2.1: d two\n{injected}- [ ] D4.1: d three\n")
        );
    }

    /// R28.2: without a shared major nothing is renumbered -- an inject
    /// numbered past the discovered groups, an unmatched chunk (injected
    /// before the round, already part of `before`) and no discovered tasks
    /// at all all return `None`.
    #[test]
    fn renumber_colliding_discovered_returns_none_without_a_collision() {
        let before = "# T\n- [ ] T1.1: a\n";
        let injected = "- [ ] T9.1: injected\n";
        let after = format!("{before}- [ ] D2.1: d two\n{injected}");
        assert_eq!(
            renumber_colliding_discovered(before, &after, &[injected.into()]),
            None
        );
        // The chunk is part of `before`, so it is not in the appended part
        // and creates no collision there.
        let early = "- [ ] T2.1: early\n";
        let before = format!("{before}{early}");
        let after = format!("{before}- [ ] D2.1: d two\n");
        assert_eq!(
            renumber_colliding_discovered(&before, &after, &[early.into()]),
            None
        );
        // No discovered tasks at all.
        let after = format!("{before}{injected}");
        assert_eq!(
            renumber_colliding_discovered(&before, &after, &[injected.into()]),
            None
        );
    }

    /// R28.2: a renumbered discovered line keeps its own line ending --
    /// CRLF, or none on an unterminated last line.
    #[test]
    fn renumber_colliding_discovered_keeps_line_endings() {
        let before = "# T\r\n- [ ] T1.1: a\r\n";
        let injected = "- [ ] T2.1: injected\r\n";
        let after = format!("{before}{injected}- [ ] D2.1: d one\r\n- [ ] D2.2: d two");
        let (text, ids) =
            renumber_colliding_discovered(before, &after, &[injected.into()]).unwrap();
        assert_eq!(ids, ["D3.1", "D3.2"]);
        assert_eq!(
            text,
            format!("{before}{injected}- [ ] D3.1: d one\r\n- [ ] D3.2: d two")
        );
    }

    /// T77.1: a rejected run's restore keeps the lines injected during the
    /// session, re-appended verbatim at the end, and skips a chunk that is
    /// already part of `before` (injected before the run started).
    #[test]
    fn restore_keeping_re_appends_injected_chunks_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        let before = "# T\n- [ ] T1.1: a\n";
        let pre_session = "- [ ] T8.1: earlier\n";
        let mid_session = "- [ ] T9.1: injected during the session  \n";
        std::fs::write(&path, format!("{before}{pre_session}{mid_session}garbage")).unwrap();
        restore_keeping(&path, before, &[pre_session.into(), mid_session.into()]).unwrap();
        // The pre-session chunk is in `before`, so it is not duplicated.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{before}{pre_session}{mid_session}")
        );
    }

    #[test]
    fn restore_keeping_without_injected_chunks_matches_restore() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        let before = "# T\n- [ ] T1.1: a\n";
        std::fs::write(&path, format!("{before}garbage")).unwrap();
        restore_keeping(&path, before, &[]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn remove_task_removes_a_pending_line_renumbers_and_keeps_every_other_byte() {
        // Mixed CRLF and LF, trailing spaces, an indented H line, a heading
        // and no trailing newline on the final line.
        let text = "# T\r\n- [ ] T1.1: gone\n  - [ ] H1.2: stays\nprose  \r\n\
                    - [ ] T1.3: [--.B-] last";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(&path, text).unwrap();
        assert_eq!(
            remove_task(&path, "T1.1", None).unwrap(),
            RemoveOutcome::Removed
        );
        // Only the id digits of renumbered lines change.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\r\n  - [ ] H1.1: stays\nprose  \r\n- [ ] T1.2: [--.B-] last"
        );
        // No temporary file is left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn remove_task_refuses_a_completed_line_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        let text = "# T\n- [x] T1.1: done\n- [ ] T1.2: b\n";
        std::fs::write(&path, text).unwrap();
        assert_eq!(
            remove_task(&path, "T1.1", None).unwrap(),
            RemoveOutcome::Completed
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        // A checked duplicate refuses the removal even alongside an
        // unchecked line with the same id.
        let dup = "# T\n- [ ] T1.1: pending\n- [x] T1.1: done\n";
        std::fs::write(&path, dup).unwrap();
        assert_eq!(
            remove_task(&path, "T1.1", None).unwrap(),
            RemoveOutcome::Completed
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), dup);
    }

    #[test]
    fn remove_task_reports_unknown_ids_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        let text = "# T\n- [ ] T1.1: a\n";
        std::fs::write(&path, text).unwrap();
        assert_eq!(
            remove_task(&path, "T9.9", None).unwrap(),
            RemoveOutcome::NotFound
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        // A missing file reads as NotFound and is not created.
        let missing = dir.path().join("none.md");
        assert_eq!(
            remove_task(&missing, "T1.1", None).unwrap(),
            RemoveOutcome::NotFound
        );
        assert!(!missing.exists());
    }

    #[test]
    fn remove_task_removes_duplicate_unchecked_lines_together() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        let text = "# T\n- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.1: dup\n";
        std::fs::write(&path, text).unwrap();
        assert_eq!(
            remove_task(&path, "T1.1", None).unwrap(),
            RemoveOutcome::Removed
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\n- [ ] T1.1: b\n"
        );
    }

    #[test]
    fn remove_task_matches_by_well_formed_id_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        // An unchecked H line is removable by its id; a malformed line
        // (`- [ ] no id`) is never touched.
        let text = "# T\n  - [ ] H2.1: human\n- [ ] no id\n- [ ] T2.1: t\n";
        std::fs::write(&path, text).unwrap();
        assert_eq!(
            remove_task(&path, "H2.1", None).unwrap(),
            RemoveOutcome::Removed
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\n- [ ] no id\n- [ ] T2.1: t\n"
        );
        // A progress token in the line does not block the id match.
        std::fs::write(&path, "- [ ] T3.1: [RP.BA] mid\n").unwrap();
        assert_eq!(
            remove_task(&path, "T3.1", None).unwrap(),
            RemoveOutcome::Removed
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn remove_text_prunes_a_heading_left_without_tasks() {
        let text = "# T\n\n## Group 1\n- [x] T1.1: a\n\n## Group 2\n- [ ] T2.1: b\n\n## Group 3\n- [ ] T3.1: c\n";
        assert_eq!(
            remove_text(text, "T2.1", None).unwrap(),
            "# T\n\n## Group 1\n- [x] T1.1: a\n\n## Group 3\n- [ ] T2.1: c\n"
        );
    }

    #[test]
    fn remove_text_keeps_a_heading_whose_section_keeps_a_task() {
        // A pending sibling keeps the heading.
        let text = "## A\n- [ ] T1.1: x\n- [ ] T1.2: y\n";
        assert_eq!(
            remove_text(text, "T1.1", None).unwrap(),
            "## A\n- [ ] T1.1: y\n"
        );
        // A malformed task line keeps the heading too.
        let text = "## A\n- [ ] T1.1: x\n- [ ] no id\n";
        assert_eq!(
            remove_text(text, "T1.1", None).unwrap(),
            "## A\n- [ ] no id\n"
        );
        // Prose under a pruned heading stays.
        let text = "## A\nprose\n- [ ] T1.1: x\n## B\n- [ ] T2.1: y\n";
        assert_eq!(
            remove_text(text, "T1.1", None).unwrap(),
            "prose\n## B\n- [ ] T2.1: y\n"
        );
    }

    #[test]
    fn remove_text_leaves_other_empty_headings_alone() {
        let text = "## A\n\n## B\n- [ ] T1.1: x\n- [ ] T1.2: y\n";
        assert_eq!(
            remove_text(text, "T1.2", None).unwrap(),
            "## A\n\n## B\n- [ ] T1.1: x\n"
        );
    }

    #[test]
    fn remove_text_closes_the_minor_gap_in_the_group() {
        let text = "- [x] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n- [ ] T2.1: d\n";
        assert_eq!(
            remove_text(text, "T1.2", None).unwrap(),
            "- [x] T1.1: a\n- [ ] T1.2: c\n- [ ] T2.1: d\n"
        );
    }

    #[test]
    fn remove_text_shifts_later_groups_when_a_group_disappears() {
        let text = "- [x] T1.1: a\n- [ ] T2.1: b\n- [ ] T3.1: c\n- [ ] T3.2: [RP.BR!] d\n";
        assert_eq!(
            remove_text(text, "T2.1", None).unwrap(),
            "- [x] T1.1: a\n- [ ] T2.1: c\n- [ ] T2.2: [RP.BR!] d\n"
        );
    }

    #[test]
    fn remove_text_never_renumbers_the_running_task() {
        let text = "- [ ] T2.3: run\n- [ ] T2.4: x\n- [ ] T2.6: y\n";
        assert_eq!(
            remove_text(text, "T2.4", Some("T2.3")).unwrap(),
            "- [ ] T2.3: run\n- [ ] T2.4: y\n"
        );
        // Without the running id, nothing is frozen and T2.3 would move.
        assert_eq!(
            remove_text(text, "T2.4", None).unwrap(),
            "- [ ] T2.1: run\n- [ ] T2.2: y\n"
        );
    }

    #[test]
    fn remove_text_refusals_leave_text_untouched() {
        let text = "- [x] T1.1: a\n- [ ] T1.2: b\n";
        assert_eq!(
            remove_text(text, "T1.1", None),
            Err(RemoveOutcome::Completed)
        );
        assert_eq!(
            remove_text(text, "T9.9", None),
            Err(RemoveOutcome::NotFound)
        );
        assert_eq!(
            remove_text(text, "nope", None),
            Err(RemoveOutcome::NotFound)
        );
    }

    #[test]
    fn remove_lines_returns_the_deletion_mask() {
        let text = "# T\n\n## A\n- [ ] T1.1: x\n- [ ] T1.2: y\n";
        let (updated, deleted) = remove_lines(text, "T1.1", None).unwrap();
        assert_eq!(updated, "# T\n\n## A\n- [ ] T1.1: y\n");
        assert_eq!(deleted, vec![false, false, false, true, false]);
        // remove_text is the same operation without the mask.
        assert_eq!(remove_text(text, "T1.1", None).unwrap(), updated);
        // A pruned heading is deleted too, keeping the correspondence.
        let text = "## A\n- [ ] T1.1: x\n## B\n- [ ] T2.1: y\n";
        let (updated, deleted) = remove_lines(text, "T1.1", None).unwrap();
        assert_eq!(updated, "## B\n- [ ] T2.1: y\n");
        assert_eq!(deleted, vec![true, true, false, false]);
    }

    #[test]
    fn rebase_moves_the_baseline_with_the_removal() {
        // The agent appended under the last heading, which the removed task
        // shared: the heading stays alive in the live file and so in the
        // rebased baseline (replaying the removal on the baseline would prune
        // it and fail the prefix check).
        let baseline = "# Tasks\n\n## Last\n- [ ] T1.1: a\n";
        let old = "# Tasks\n\n## Last\n- [ ] T1.1: a\n- [ ] D2.1: b\n";
        let (updated, deleted) = remove_lines(old, "T1.1", None).unwrap();
        let (new_baseline, ledger) =
            rebase_removal(old, &updated, &deleted, "T1.1", None, Some(baseline), &[]);
        assert_eq!(new_baseline.as_deref(), Some("# Tasks\n\n## Last\n"));
        assert!(ledger.is_empty());
        // The rebased baseline is a prefix of the live file, so the run's
        // check still sees exactly the agent's append.
        assert!(updated.starts_with(new_baseline.as_deref().unwrap()));
    }

    #[test]
    fn rebase_keeps_the_removal_when_the_agent_edited_existing_lines() {
        // The agent already ticked a line: the run is rejected either way,
        // and the restore's baseline must still omit the removed task.
        let baseline = "# Tasks\n- [ ] T1.1: a\n- [ ] T1.2: b\n";
        let old = "# Tasks\n- [x] T1.1: a\n- [ ] T1.2: b\n- [ ] D2.1: c\n";
        let (updated, deleted) = remove_lines(old, "T1.2", None).unwrap();
        let (new_baseline, ledger) =
            rebase_removal(old, &updated, &deleted, "T1.2", None, Some(baseline), &[]);
        assert_eq!(new_baseline.as_deref(), Some("# Tasks\n- [ ] T1.1: a\n"));
        assert!(ledger.is_empty());
        // A removal the baseline does not contain leaves it unchanged.
        let (new_baseline, _) =
            rebase_removal(old, &updated, &deleted, "T9.9", None, Some(baseline), &[]);
        assert_eq!(new_baseline.as_deref(), Some(baseline));
    }

    #[test]
    fn rebase_follows_an_injected_chunk_into_its_renumbered_line() {
        let baseline = "# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: b\n- [ ] T3.1: c\n";
        let old = "# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: b\n- [ ] T3.1: c\n- [ ] T4.1: injected\n";
        let chunk = "- [ ] T4.1: injected\n".to_string();
        let (updated, deleted) = remove_lines(old, "T2.1", None).unwrap();
        let (new_baseline, ledger) = rebase_removal(
            old,
            &updated,
            &deleted,
            "T2.1",
            None,
            Some(baseline),
            &[chunk],
        );
        // The removed group shifts the later lines down, injected one included.
        assert_eq!(
            new_baseline.as_deref(),
            Some("# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: c\n")
        );
        assert_eq!(ledger, vec!["- [ ] T3.1: injected\n".to_string()]);
    }

    #[test]
    fn rebase_drops_a_chunk_whose_line_is_gone() {
        // The injected line itself was removed during the run: a restore must
        // not bring it back.
        let baseline = "# Tasks\n- [ ] T1.1: a\n";
        let old = "# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: injected\n";
        let chunk = "- [ ] T2.1: injected\n".to_string();
        let (updated, deleted) = remove_lines(old, "T2.1", None).unwrap();
        let (new_baseline, ledger) = rebase_removal(
            old,
            &updated,
            &deleted,
            "T2.1",
            None,
            Some(baseline),
            &[chunk],
        );
        assert_eq!(new_baseline.as_deref(), Some("# Tasks\n- [ ] T1.1: a\n"));
        assert!(ledger.is_empty());

        // Injected before the run, so inside the baseline's region: also
        // dropped, or a restore would re-append the stale text.
        let baseline = "# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: early\n";
        let chunk = "- [ ] T2.1: early\n".to_string();
        let (updated, deleted) = remove_lines(baseline, "T2.1", None).unwrap();
        let (new_baseline, ledger) = rebase_removal(
            baseline,
            &updated,
            &deleted,
            "T2.1",
            None,
            Some(baseline),
            &[chunk],
        );
        assert_eq!(new_baseline.as_deref(), Some("# Tasks\n- [ ] T1.1: a\n"));
        assert!(ledger.is_empty());

        // A chunk carrying the removed id is dropped even when its old text
        // is nowhere in the file (the agent rewrote the line).
        let old = "# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: rewritten\n";
        let chunk = "- [ ] T2.1: original\n".to_string();
        let (updated, deleted) = remove_lines(old, "T2.1", None).unwrap();
        let (_, ledger) = rebase_removal(old, &updated, &deleted, "T2.1", None, None, &[chunk]);
        assert!(ledger.is_empty());
    }

    #[test]
    fn rebase_keeps_a_chunk_the_agent_deleted() {
        // Found nowhere and not the removed id: the agent deleted the line,
        // and a restore should bring it back.
        let baseline = "# Tasks\n- [ ] T1.1: a\n";
        let old = "# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: b\n";
        let chunk = "- [ ] T9.1: gone\n".to_string();
        let (updated, deleted) = remove_lines(old, "T2.1", None).unwrap();
        let (_, ledger) = rebase_removal(
            old,
            &updated,
            &deleted,
            "T2.1",
            None,
            Some(baseline),
            std::slice::from_ref(&chunk),
        );
        assert_eq!(ledger, vec![chunk]);
    }

    #[test]
    fn rebase_without_a_baseline_updates_only_the_ledger() {
        let old = "# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: injected\n";
        let chunk = "- [ ] T2.1: injected\n".to_string();
        let (updated, deleted) = remove_lines(old, "T2.1", None).unwrap();
        let (new_baseline, ledger) =
            rebase_removal(old, &updated, &deleted, "T2.1", None, None, &[chunk]);
        assert_eq!(new_baseline, None);
        assert!(ledger.is_empty());
    }

    #[test]
    fn rebase_keeps_a_leading_newline_only_when_the_baseline_needs_it() {
        // The baseline's unterminated last line gained its terminator from
        // the injected chunk's separator; the rebased baseline ends in `\n`,
        // so the separator is dropped.
        let baseline = "# Tasks\n- [ ] T1.1: a";
        let old = "# Tasks\n- [ ] T1.1: a\n- [ ] T2.1: x\n";
        let chunk = "\n- [ ] T2.1: x\n".to_string();
        let (updated, deleted) = remove_lines(old, "T1.1", None).unwrap();
        let (new_baseline, ledger) = rebase_removal(
            old,
            &updated,
            &deleted,
            "T1.1",
            None,
            Some(baseline),
            &[chunk],
        );
        assert_eq!(new_baseline.as_deref(), Some("# Tasks\n"));
        assert_eq!(ledger, vec!["- [ ] T2.1: x\n".to_string()]);

        // The agent edited an existing line, so the baseline is rebased by
        // replay and stays unterminated: the separator is kept.
        let baseline = "# Tasks\n- [ ] T1.1: a\n- [ ] T1.2: b";
        let old = "# Tasks\n- [ ] T1.1: a\n- [ ] T1.2: B\n- [ ] T2.1: x\n";
        let chunk = "\n- [ ] T2.1: x\n".to_string();
        let (updated, deleted) = remove_lines(old, "T1.1", None).unwrap();
        let (new_baseline, ledger) = rebase_removal(
            old,
            &updated,
            &deleted,
            "T1.1",
            None,
            Some(baseline),
            &[chunk],
        );
        assert_eq!(new_baseline.as_deref(), Some("# Tasks\n- [ ] T1.1: b"));
        assert_eq!(ledger, vec!["\n- [ ] T2.1: x\n".to_string()]);
    }

    #[test]
    fn remove_task_prunes_and_renumbers_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(
            &path,
            "## A\r\n- [x] T1.1: a\r\n## B\r\n- [ ] T2.1: b\r\n## C\r\n- [ ] T3.1: c\r\n",
        )
        .unwrap();
        assert_eq!(
            remove_task(&path, "T2.1", None).unwrap(),
            RemoveOutcome::Removed
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "## A\r\n- [x] T1.1: a\r\n## C\r\n- [ ] T2.1: c\r\n"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn renumber_pending_closes_a_minor_gap_after_the_last_done_task() {
        let text = "- [x] T1.1: a\n- [ ] T1.3: b\n- [ ] T1.4: c\n";
        assert_eq!(
            renumber_pending(text, None),
            "- [x] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n"
        );
    }

    #[test]
    fn renumber_pending_makes_group_numbers_contiguous() {
        let text = "- [x] T1.1: a\n- [ ] T3.1: b\n- [ ] T3.2: c\n- [ ] T5.1: d\n";
        assert_eq!(
            renumber_pending(text, None),
            "- [x] T1.1: a\n- [ ] T2.1: b\n- [ ] T2.2: c\n- [ ] T3.1: d\n"
        );
    }

    #[test]
    fn renumber_pending_continues_the_running_task_group() {
        let text = "- [x] T1.1: a\n- [ ] T2.2: run\n- [ ] T2.5: b\n- [ ] T4.1: c\n";
        assert_eq!(
            renumber_pending(text, Some("T2.2")),
            "- [x] T1.1: a\n- [ ] T2.2: run\n- [ ] T2.3: b\n- [ ] T3.1: c\n"
        );
    }

    #[test]
    fn renumber_pending_never_touches_lines_up_to_the_last_done_or_running_task() {
        let text = "- [ ] T1.5: p\n- [x] T1.2: d\n- [ ] T1.7: q\n- [ ] T2.4: r\n";
        assert_eq!(
            renumber_pending(text, None),
            "- [ ] T1.5: p\n- [x] T1.2: d\n- [ ] T1.6: q\n- [ ] T2.1: r\n"
        );
    }

    #[test]
    fn renumber_pending_keeps_progress_tokens_headings_prose_and_malformed_lines() {
        let text = "# T\r\n- [x] T1.1: a\r\n## Group 2\n- [ ] T3.2: [RP.BR!] b\r\nprose\n- [ ] no id\n- [X] T9.9: up\n\n## Group 4\n  - [ ] H5.4: [RP.BR!] human\n- [ ] 5.9: last";
        let want = "# T\r\n- [x] T1.1: a\r\n## Group 2\n- [ ] T2.1: [RP.BR!] b\r\nprose\n- [ ] no id\n- [X] T9.9: up\n\n## Group 4\n  - [ ] H3.1: [RP.BR!] human\n- [ ] 3.2: last";
        assert_eq!(renumber_pending(text, None), want);
    }

    #[test]
    fn renumber_pending_returns_contiguous_text_unchanged() {
        assert_eq!(renumber_pending(BASE, None), BASE);
        let text = "- [x] T1.1: a\n- [ ] T1.2: b";
        assert_eq!(renumber_pending(text, None), text);
    }

    #[test]
    fn renumber_pending_without_frozen_tasks_keeps_the_first_group_number() {
        let text = "- [ ] T4.2: a\n- [ ] T4.3: b\n- [ ] T6.1: c\n";
        assert_eq!(
            renumber_pending(text, None),
            "- [ ] T4.1: a\n- [ ] T4.2: b\n- [ ] T5.1: c\n"
        );
        assert_eq!(renumber_pending("", None), "");
        assert_eq!(renumber_pending("# T\nprose\n", None), "# T\nprose\n");
    }

    #[test]
    fn renumber_pending_separates_duplicate_pending_ids() {
        let text = "- [x] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.2: c\n";
        assert_eq!(
            renumber_pending(text, None),
            "- [x] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n"
        );
    }

    #[test]
    fn find_pending_classifies_completed_running_missing_and_pending_ids() {
        let text =
            "## H\n- [ ] T1.2: a\n- [x] T1.1: d\n- [ ] T1.1: dup\n- [ ] no id\n- [ ] T2.1: b\n";
        assert_eq!(
            find_pending(text, "T1.1", None),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            find_pending(text, "T2.1", Some("T2.1")),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            find_pending(text, "T9.9", None),
            Err(TaskEditOutcome::NotFound)
        );
        assert_eq!(
            find_pending(text, "no id", None),
            Err(TaskEditOutcome::NotFound)
        );
        assert_eq!(find_pending(text, "T1.2", None), Ok(1));
        assert_eq!(find_pending(text, "T2.1", None), Ok(5));
    }

    #[test]
    fn edit_task_replaces_the_description_and_keeps_id_checkbox_and_token() {
        assert_eq!(
            edit_task("- [ ] T1.2: [RP.B-] old text\n", "T1.2", "new text", None),
            Ok("- [ ] T1.2: [RP.B-] new text\n".to_string())
        );
        assert_eq!(
            edit_task("- [ ] T1.2: old\n", "T1.2", "new", None),
            Ok("- [ ] T1.2: new\n".to_string())
        );
        assert_eq!(
            edit_task("- [ ] T1.2: [RP.B-]\n", "T1.2", "new", None),
            Ok("- [ ] T1.2: [RP.B-] new\n".to_string())
        );
        assert_eq!(
            edit_task("- [ ] T1.2: [RP.BR!] old\n", "T1.2", "new", None),
            Ok("- [ ] T1.2: [RP.BR!] new\n".to_string())
        );
    }

    #[test]
    fn edit_task_keeps_every_other_line_byte_identical() {
        let text = "## Head\r\nprose  \r\n- [ ] T1.1: a\r\n- [x] T1.2: done\n  - [ ] H3.1: x\n- [ ] T2.1: last";
        assert_eq!(
            edit_task(text, "T1.1", "b", None),
            Ok(
                "## Head\r\nprose  \r\n- [ ] T1.1: b\r\n- [x] T1.2: done\n  - [ ] H3.1: x\n- [ ] T2.1: last"
                    .to_string()
            )
        );
        assert_eq!(
            edit_task(text, "H3.1", "y", None),
            Ok(
                "## Head\r\nprose  \r\n- [ ] T1.1: a\r\n- [x] T1.2: done\n  - [ ] H3.1: y\n- [ ] T2.1: last"
                    .to_string()
            )
        );
        assert_eq!(
            edit_task(text, "T2.1", "z", None),
            Ok(
                "## Head\r\nprose  \r\n- [ ] T1.1: a\r\n- [x] T1.2: done\n  - [ ] H3.1: x\n- [ ] T2.1: z"
                    .to_string()
            )
        );
    }

    #[test]
    fn edit_task_trims_the_new_description() {
        assert_eq!(
            edit_task("- [ ] T1.2: old\n", "T1.2", "  new  ", None),
            Ok("- [ ] T1.2: new\n".to_string())
        );
    }

    #[test]
    fn edit_task_rejects_empty_and_multi_line_text() {
        for bad in ["", "   ", "a\nb", "a\r\nb", "a\rb"] {
            assert_eq!(
                edit_task("- [ ] T1.2: old\n", "T1.2", bad, None),
                Err(TaskEditOutcome::Invalid),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn edit_task_rejects_text_that_reads_as_a_progress_token() {
        for bad in ["[RP.B-] x", "[RP.B-]"] {
            assert_eq!(
                edit_task("- [ ] T1.2: old\n", "T1.2", bad, None),
                Err(TaskEditOutcome::Invalid),
                "{bad:?}"
            );
        }
        assert_eq!(
            edit_task("- [ ] T1.2: old\n", "T1.2", "[note] x", None),
            Ok("- [ ] T1.2: [note] x\n".to_string())
        );
    }

    #[test]
    fn edit_task_refuses_completed_running_and_missing_tasks() {
        let text = "- [x] T1.1: d\n- [ ] T1.2: a\n- [ ] no id\n";
        assert_eq!(
            edit_task(text, "T1.1", "n", None),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            edit_task(text, "T1.2", "n", Some("T1.2")),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            edit_task(text, "T9.9", "n", None),
            Err(TaskEditOutcome::NotFound)
        );
        assert_eq!(
            edit_task(text, "no id", "n", None),
            Err(TaskEditOutcome::NotFound)
        );
    }

    #[test]
    fn edit_task_edits_only_the_first_pending_duplicate() {
        assert_eq!(
            edit_task("- [ ] T1.2: a\n- [ ] T1.2: b\n", "T1.2", "n", None),
            Ok("- [ ] T1.2: n\n- [ ] T1.2: b\n".to_string())
        );
    }

    #[test]
    fn edit_task_result_parses_back_to_the_new_description() {
        let out = edit_task("- [ ] T1.2: [RP.B-] old\n", "T1.2", "new text", None).unwrap();
        let tasks = task::parse(&out);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].description, "new text");
        assert_eq!(tasks[0].id, "T1.2");
        assert!(!tasks[0].done);
    }

    fn moved(text: &str, id: &str, dir: MoveDirection, running: Option<&str>) -> (String, String) {
        let m = move_task(text, id, dir, running).unwrap();
        (m.text, m.id)
    }

    const TWO_GROUPS: &str =
        "## P1\n- [ ] T1.1: a\n- [ ] T1.2: b\n## P2\n- [ ] T2.1: c\n- [ ] T2.2: d\n";

    #[test]
    fn move_task_swaps_with_the_neighbour_inside_a_group() {
        let text = "- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n";
        assert_eq!(
            moved(text, "T1.2", MoveDirection::Up, None),
            (
                "- [ ] T1.1: b\n- [ ] T1.2: a\n- [ ] T1.3: c\n".to_string(),
                "T1.1".to_string()
            )
        );
        assert_eq!(
            moved(text, "T1.2", MoveDirection::Down, None),
            (
                "- [ ] T1.1: a\n- [ ] T1.2: c\n- [ ] T1.3: b\n".to_string(),
                "T1.3".to_string()
            )
        );
    }

    #[test]
    fn move_task_up_across_a_group_boundary_joins_the_previous_group() {
        assert_eq!(
            moved(TWO_GROUPS, "T2.1", MoveDirection::Up, None),
            (
                "## P1\n- [ ] T1.1: a\n- [ ] T1.2: c\n- [ ] T1.3: b\n## P2\n- [ ] T2.1: d\n"
                    .to_string(),
                "T1.2".to_string()
            )
        );
    }

    #[test]
    fn move_task_down_across_a_group_boundary_joins_the_next_group() {
        assert_eq!(
            moved(TWO_GROUPS, "T1.2", MoveDirection::Down, None),
            (
                "## P1\n- [ ] T1.1: a\n## P2\n- [ ] T2.1: c\n- [ ] T2.2: b\n- [ ] T2.3: d\n"
                    .to_string(),
                "T2.2".to_string()
            )
        );
    }

    #[test]
    fn move_task_emptying_a_group_prunes_its_heading_and_renumbers_later_groups() {
        let text = "## P1\n- [ ] T1.1: a\n\n## P2\n- [ ] T2.1: b\n\n## P3\n- [ ] T3.1: c\n";
        assert_eq!(
            moved(text, "T2.1", MoveDirection::Up, None),
            (
                "## P1\n- [ ] T1.1: b\n- [ ] T1.2: a\n\n## P3\n- [ ] T2.1: c\n".to_string(),
                "T1.1".to_string()
            )
        );
    }

    #[test]
    fn move_task_skips_invisible_lines_and_keeps_prefixes_and_tokens() {
        let text = "- [ ] T1.1: [RP.B-] a\n  prose\n- [ ] no id\n- [ ] H1.2: b\n";
        assert_eq!(
            moved(text, "H1.2", MoveDirection::Up, None),
            (
                "- [ ] H1.1: b\n- [ ] T1.2: [RP.B-] a\n  prose\n- [ ] no id\n".to_string(),
                "H1.1".to_string()
            )
        );
    }

    #[test]
    fn move_task_refuses_when_there_is_no_neighbour() {
        let text = "- [ ] T1.1: a\n- [ ] T1.2: b\n";
        assert_eq!(
            move_task(text, "T1.1", MoveDirection::Up, None),
            Err(TaskEditOutcome::Invalid)
        );
        assert_eq!(
            move_task(text, "T1.2", MoveDirection::Down, None),
            Err(TaskEditOutcome::Invalid)
        );
    }

    #[test]
    fn move_task_refuses_to_cross_done_and_running_tasks() {
        assert_eq!(
            move_task(
                "- [x] T1.1: d\n- [ ] T1.2: a\n",
                "T1.2",
                MoveDirection::Up,
                None
            ),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            move_task(
                "- [ ] T1.1: r\n- [ ] T1.2: a\n",
                "T1.2",
                MoveDirection::Up,
                Some("T1.1")
            ),
            Err(TaskEditOutcome::Running)
        );
        let text = "- [ ] T1.1: a\n- [ ] T1.2: b\n- [x] T1.3: c\n";
        assert_eq!(
            move_task(text, "T1.2", MoveDirection::Up, None),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            move_task(text, "T1.2", MoveDirection::Down, None),
            Err(TaskEditOutcome::Completed)
        );
    }

    #[test]
    fn move_task_refuses_to_change_the_running_tasks_group() {
        let text = "- [ ] T1.1: r\n- [ ] T1.2: a\n- [ ] T2.1: b\n";
        assert_eq!(
            move_task(text, "T2.1", MoveDirection::Up, Some("T1.1")),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            move_task(text, "T1.2", MoveDirection::Down, Some("T1.1")),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            moved(
                "- [ ] T2.1: r\n- [ ] T2.2: a\n- [ ] T2.3: b\n",
                "T2.3",
                MoveDirection::Up,
                Some("T2.1")
            ),
            (
                "- [ ] T2.1: r\n- [ ] T2.2: b\n- [ ] T2.3: a\n".to_string(),
                "T2.2".to_string()
            )
        );
    }

    #[test]
    fn move_task_reports_the_targets_own_refusals() {
        let text = "- [x] T1.1: d\n- [ ] T1.2: r\n- [ ] T1.3: a\n- [ ] no id\n";
        assert_eq!(
            move_task(text, "T1.1", MoveDirection::Down, Some("T1.2")),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            move_task(text, "T1.2", MoveDirection::Down, Some("T1.2")),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            move_task(text, "T9.9", MoveDirection::Up, None),
            Err(TaskEditOutcome::NotFound)
        );
        assert_eq!(
            move_task(text, "no id", MoveDirection::Up, None),
            Err(TaskEditOutcome::NotFound)
        );
    }

    #[test]
    fn move_task_preserves_crlf_and_an_unterminated_last_line() {
        assert_eq!(
            moved(
                "- [ ] T1.1: a\r\n- [ ] T1.2: b",
                "T1.2",
                MoveDirection::Up,
                None
            ),
            (
                "- [ ] T1.1: b\r\n- [ ] T1.2: a".to_string(),
                "T1.1".to_string()
            )
        );
        assert_eq!(
            moved(
                "- [ ] T1.1: a\n- [ ] T1.2: b",
                "T1.1",
                MoveDirection::Down,
                None
            ),
            (
                "- [ ] T1.1: b\n- [ ] T1.2: a".to_string(),
                "T1.2".to_string()
            )
        );
    }

    #[test]
    fn move_task_keeps_done_ids_and_continues_their_group() {
        assert_eq!(
            moved(
                "- [x] T1.1: d\n- [ ] T1.2: a\n- [ ] T2.1: b\n",
                "T2.1",
                MoveDirection::Up,
                None
            ),
            (
                "- [x] T1.1: d\n- [ ] T1.2: b\n- [ ] T1.3: a\n".to_string(),
                "T1.2".to_string()
            )
        );
    }

    #[test]
    fn move_task_round_trips_and_the_result_parses_back() {
        let (up, up_id) = moved(TWO_GROUPS, "T2.1", MoveDirection::Up, None);
        assert_eq!(up_id, "T1.2");
        let tasks = task::parse(&up);
        let got: Vec<(&str, &str)> = tasks
            .iter()
            .map(|t| (t.id.as_str(), t.description.as_str()))
            .collect();
        assert_eq!(
            got,
            [("T1.1", "a"), ("T1.2", "c"), ("T1.3", "b"), ("T2.1", "d")]
        );
        let (back, back_id) = moved(&up, &up_id, MoveDirection::Down, None);
        assert_eq!(back_id, "T1.3");
        assert_eq!(
            back,
            "## P1\n- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n## P2\n- [ ] T2.1: d\n"
        );
    }

    fn indented(text: &str, id: &str, running: Option<&str>) -> (String, String) {
        let m = indent_task(text, id, running).unwrap();
        (m.text, m.id)
    }

    fn pair(text: &str, id: &str) -> (String, String) {
        (text.to_string(), id.to_string())
    }

    #[test]
    fn indent_task_first_task_of_a_group_joins_the_end_of_the_previous_group() {
        assert_eq!(
            indented(TWO_GROUPS, "T2.1", None),
            pair(
                "## P1\n- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n## P2\n- [ ] T2.1: d\n",
                "T1.3"
            )
        );
    }

    #[test]
    fn indent_task_last_task_moves_above_its_old_siblings() {
        assert_eq!(
            indented(TWO_GROUPS, "T2.2", None),
            pair(
                "## P1\n- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: d\n## P2\n- [ ] T2.1: c\n",
                "T1.3"
            )
        );
    }

    #[test]
    fn indent_task_only_task_of_a_group_prunes_its_heading_and_shifts_later_groups() {
        assert_eq!(
            indented(
                "## P1\n- [ ] T1.1: a\n\n## P2\n- [ ] T2.1: b\n\n## P3\n- [ ] T3.1: c\n",
                "T2.1",
                None
            ),
            pair(
                "## P1\n- [ ] T1.1: a\n- [ ] T1.2: b\n\n## P3\n- [ ] T2.1: c\n",
                "T1.2"
            )
        );
    }

    #[test]
    fn indent_task_refuses_the_first_group() {
        assert_eq!(
            indent_task(TWO_GROUPS, "T1.1", None),
            Err(TaskEditOutcome::Invalid)
        );
        assert_eq!(
            indent_task(TWO_GROUPS, "T1.2", None),
            Err(TaskEditOutcome::Invalid)
        );
        assert_eq!(
            indent_task("- [ ] T1.1: a\n", "T1.1", None),
            Err(TaskEditOutcome::Invalid)
        );
    }

    #[test]
    fn indent_task_skips_invisible_lines_and_keeps_prefixes_and_tokens() {
        assert_eq!(
            indented(
                "- [ ] T1.1: a\n  prose\n## P2\n- [ ] no id\n- [ ] H2.1: [RP.B-] b\n",
                "H2.1",
                None
            ),
            pair(
                "- [ ] T1.1: a\n- [ ] H1.2: [RP.B-] b\n  prose\n## P2\n- [ ] no id\n",
                "H1.2"
            )
        );
    }

    #[test]
    fn indent_task_refuses_joining_a_fully_done_group() {
        let text = "- [x] T1.1: d\n- [ ] T2.1: a\n- [ ] T2.2: b\n";
        for id in ["T2.1", "T2.2"] {
            assert_eq!(indent_task(text, id, None), Err(TaskEditOutcome::Completed));
        }
        assert_eq!(
            indent_task(
                "- [x] T1.1: d\n- [x] T1.2: e\n- [ ] T2.1: a\n",
                "T2.1",
                None
            ),
            Err(TaskEditOutcome::Completed)
        );
    }

    #[test]
    fn indent_task_joins_a_partly_done_group() {
        assert_eq!(
            indented(
                "- [x] T1.1: d\n- [ ] T1.2: e\n- [ ] T2.1: a\n- [ ] T2.2: b\n",
                "T2.2",
                None
            ),
            pair(
                "- [x] T1.1: d\n- [ ] T1.2: e\n- [ ] T1.3: b\n- [ ] T2.1: a\n",
                "T1.3"
            )
        );
    }

    #[test]
    fn indent_task_refuses_a_fully_done_group_across_a_heading() {
        let text = "## P1\n- [x] T1.1: d\n- [x] T1.2: e\n\n## P2\n- [ ] T2.1: a\n- [ ] T2.2: b\n";
        for id in ["T2.1", "T2.2"] {
            assert_eq!(indent_task(text, id, None), Err(TaskEditOutcome::Completed));
        }
    }

    #[test]
    fn indent_task_refuses_to_cross_done_and_running_tasks() {
        assert_eq!(
            indent_task(
                "- [ ] T1.1: a\n- [x] T2.1: d\n- [ ] T2.2: b\n",
                "T2.2",
                None
            ),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            indent_task(
                "- [ ] T1.1: a\n- [ ] T2.1: b\n- [x] T3.1: d\n",
                "T2.1",
                None
            ),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            indent_task(
                "- [ ] T1.1: a\n- [ ] T2.1: r\n- [ ] T2.2: b\n",
                "T2.2",
                Some("T2.1")
            ),
            Err(TaskEditOutcome::Running)
        );
    }

    #[test]
    fn indent_task_refuses_to_change_the_running_tasks_group() {
        assert_eq!(
            indent_task(
                "- [ ] T1.1: r\n- [ ] T1.2: a\n- [ ] T2.1: b\n",
                "T2.1",
                Some("T1.1")
            ),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            indented(
                "- [ ] T1.1: r\n- [ ] T2.1: a\n- [ ] T3.1: b\n",
                "T3.1",
                Some("T1.1")
            ),
            pair("- [ ] T1.1: r\n- [ ] T2.1: a\n- [ ] T2.2: b\n", "T2.2")
        );
    }

    #[test]
    fn indent_task_reports_the_targets_own_refusals() {
        let text = "- [x] T1.1: d\n- [ ] T1.2: r\n- [ ] T1.3: a\n- [ ] no id\n";
        assert_eq!(
            indent_task(text, "T1.1", Some("T1.2")),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            indent_task(text, "T1.2", Some("T1.2")),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            indent_task(text, "T9.9", None),
            Err(TaskEditOutcome::NotFound)
        );
        assert_eq!(
            indent_task(text, "no id", None),
            Err(TaskEditOutcome::NotFound)
        );
    }

    #[test]
    fn indent_task_preserves_crlf_and_an_unterminated_last_line() {
        assert_eq!(
            indented("- [ ] T1.1: a\r\n- [ ] T2.1: b", "T2.1", None),
            pair("- [ ] T1.1: a\r\n- [ ] T1.2: b", "T1.2")
        );
        assert_eq!(
            indented("- [ ] T1.1: a\n- [ ] T2.1: b\n- [ ] T2.2: c", "T2.2", None),
            pair("- [ ] T1.1: a\n- [ ] T1.2: c\n- [ ] T2.1: b", "T1.2")
        );
    }

    #[test]
    fn indent_task_result_parses_back() {
        let (text, id) = indented(TWO_GROUPS, "T2.1", None);
        assert_eq!(id, "T1.3");
        let tasks = task::parse(&text);
        let got: Vec<(&str, &str)> = tasks
            .iter()
            .map(|t| (t.id.as_str(), t.description.as_str()))
            .collect();
        assert_eq!(
            got,
            [("T1.1", "a"), ("T1.2", "b"), ("T1.3", "c"), ("T2.1", "d")]
        );
    }

    fn outdented(text: &str, id: &str, running: Option<&str>) -> (String, String) {
        let m = outdent_task(text, id, running).unwrap();
        (m.text, m.id)
    }

    #[test]
    fn outdent_task_middle_task_starts_a_new_group_and_shifts_later_groups() {
        assert_eq!(
            outdented(TWO_GROUPS, "T1.2", None),
            pair(
                "## P1\n- [ ] T1.1: a\n- [ ] T2.1: b\n## P2\n- [ ] T3.1: c\n- [ ] T3.2: d\n",
                "T2.1"
            )
        );
    }

    #[test]
    fn outdent_task_takes_the_later_siblings_along() {
        assert_eq!(
            outdented(
                "- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n- [ ] T2.1: d\n",
                "T1.2",
                None
            ),
            pair(
                "- [ ] T1.1: a\n- [ ] T2.1: b\n- [ ] T2.2: c\n- [ ] T3.1: d\n",
                "T2.1"
            )
        );
    }

    #[test]
    fn outdent_task_last_task_of_a_group() {
        assert_eq!(
            outdented(
                "- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n- [ ] T2.1: d\n",
                "T1.3",
                None
            ),
            pair(
                "- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T2.1: c\n- [ ] T3.1: d\n",
                "T2.1"
            )
        );
        assert_eq!(
            outdented(TWO_GROUPS, "T2.2", None),
            pair(
                "## P1\n- [ ] T1.1: a\n- [ ] T1.2: b\n## P2\n- [ ] T2.1: c\n- [ ] T3.1: d\n",
                "T3.1"
            )
        );
    }

    #[test]
    fn outdent_task_refuses_the_first_or_only_task_of_a_group() {
        assert_eq!(
            outdent_task(TWO_GROUPS, "T1.1", None),
            Err(TaskEditOutcome::Invalid)
        );
        assert_eq!(
            outdent_task(TWO_GROUPS, "T2.1", None),
            Err(TaskEditOutcome::Invalid)
        );
        assert_eq!(
            outdent_task("- [ ] T1.1: a\n", "T1.1", None),
            Err(TaskEditOutcome::Invalid)
        );
    }

    #[test]
    fn outdent_task_skips_invisible_lines_and_keeps_prefixes_tokens_and_headings() {
        assert_eq!(
            outdented(
                "- [ ] T1.1: a\n  prose\n- [ ] no id\n- [ ] H1.2: [RP.B-] b\n## P2\n- [ ] T2.1: c\n",
                "H1.2",
                None
            ),
            pair(
                "- [ ] T1.1: a\n  prose\n- [ ] no id\n- [ ] H2.1: [RP.B-] b\n## P2\n- [ ] T3.1: c\n",
                "H2.1"
            )
        );
    }

    #[test]
    fn outdent_task_splits_a_group_after_a_done_task() {
        assert_eq!(
            outdented(
                "- [x] T1.1: d\n- [ ] T1.2: a\n- [ ] T1.3: b\n- [ ] T2.1: c\n",
                "T1.2",
                None
            ),
            pair(
                "- [x] T1.1: d\n- [ ] T2.1: a\n- [ ] T2.2: b\n- [ ] T3.1: c\n",
                "T2.1"
            )
        );
    }

    #[test]
    fn outdent_task_refuses_to_cross_done_and_running_tasks() {
        assert_eq!(
            outdent_task(
                "- [ ] T1.1: a\n- [ ] T1.2: b\n- [x] T1.3: d\n",
                "T1.2",
                None
            ),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            outdent_task(
                "- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T2.1: c\n- [x] T2.2: d\n",
                "T1.2",
                None
            ),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            outdent_task(
                "- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T2.1: r\n",
                "T1.2",
                Some("T2.1")
            ),
            Err(TaskEditOutcome::Running)
        );
    }

    #[test]
    fn outdent_task_refuses_to_change_the_running_tasks_group() {
        assert_eq!(
            outdent_task(
                "- [ ] T1.1: r\n- [ ] T1.2: a\n- [ ] T1.3: b\n",
                "T1.3",
                Some("T1.1")
            ),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            outdented(
                "- [ ] T1.1: r\n- [ ] T2.1: a\n- [ ] T2.2: b\n",
                "T2.2",
                Some("T1.1")
            ),
            pair("- [ ] T1.1: r\n- [ ] T2.1: a\n- [ ] T3.1: b\n", "T3.1")
        );
    }

    #[test]
    fn outdent_task_reports_the_targets_own_refusals() {
        let text = "- [x] T1.1: d\n- [ ] T1.2: r\n- [ ] T1.3: a\n- [ ] no id\n";
        assert_eq!(
            outdent_task(text, "T1.1", Some("T1.2")),
            Err(TaskEditOutcome::Completed)
        );
        assert_eq!(
            outdent_task(text, "T1.2", Some("T1.2")),
            Err(TaskEditOutcome::Running)
        );
        assert_eq!(
            outdent_task(text, "T9.9", None),
            Err(TaskEditOutcome::NotFound)
        );
        assert_eq!(
            outdent_task(text, "no id", None),
            Err(TaskEditOutcome::NotFound)
        );
    }

    #[test]
    fn outdent_task_preserves_crlf_and_an_unterminated_last_line() {
        assert_eq!(
            outdented("- [ ] T1.1: a\r\n- [ ] T1.2: b", "T1.2", None),
            pair("- [ ] T1.1: a\r\n- [ ] T2.1: b", "T2.1")
        );
        assert_eq!(
            outdented("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T2.1: c", "T1.2", None),
            pair("- [ ] T1.1: a\n- [ ] T2.1: b\n- [ ] T3.1: c", "T2.1")
        );
    }

    #[test]
    fn outdent_task_refuses_a_major_overflow() {
        assert_eq!(
            outdent_task(
                "- [ ] T18446744073709551615.1: a\n- [ ] T18446744073709551615.2: b\n",
                "T18446744073709551615.2",
                None
            ),
            Err(TaskEditOutcome::Invalid)
        );
    }

    #[test]
    fn outdent_task_round_trips_with_indent_and_parses_back() {
        let (text, id) = outdented(TWO_GROUPS, "T1.2", None);
        assert_eq!(id, "T2.1");
        let tasks = task::parse(&text);
        let got: Vec<(&str, &str)> = tasks
            .iter()
            .map(|t| (t.id.as_str(), t.description.as_str()))
            .collect();
        assert_eq!(
            got,
            [("T1.1", "a"), ("T2.1", "b"), ("T3.1", "c"), ("T3.2", "d")]
        );
        assert_eq!(indented(&text, "T2.1", None), pair(TWO_GROUPS, "T1.2"));
    }

    #[test]
    fn last_group_with_r_tasks() {
        let file = "- [x] T3.4: a\n- [ ] R3.5: b\n";
        let group = last_group(file).unwrap();
        assert_eq!(group.number, 3);
        let ids: Vec<&str> = group.tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["T3.4", "R3.5"]);
        let done: Vec<bool> = group.tasks.iter().map(|t| t.done).collect();
        assert_eq!(done, [true, false]);
        assert_eq!(group.highest_minor, 5);
        assert_eq!(group.pending, 1);
    }

    #[test]
    fn next_task_number_with_r_tasks_in_d_group() {
        let file = "- [ ] D5.1: x\n- [ ] R5.2: y\n";
        assert_eq!(next_task_number(file), 6);
    }

    #[test]
    fn normalize_injected_keeps_r_id() {
        let file = "- [ ] T3.4: a\n";
        assert_eq!(normalize_injected("R3.5: fix", file), "- [ ] R3.5: fix");
    }

    #[test]
    fn validate_append_with_r_tasks_fails() {
        let before = "- [x] T3.1: a\n- [ ] R3.2: b\n";
        let err = validate_append_ids(before, &format!("{before}- [ ] R3.3: c\n")).unwrap_err();
        assert!(err.contains("T-prefixed"), "{err}");
    }

    #[test]
    fn cleanup_keeps_r_tasks_in_group() {
        let text = "- [x] T1.1: a\n- [ ] R1.2: b\n- [x] T2.1: c\n";
        assert_eq!(cleanup_text(text), None);
    }

    #[test]
    fn write_progress_preserves_r_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TASKS.md");
        std::fs::write(&path, "# T\n- [ ] R3.5: fix\n").unwrap();
        let tasks = load(&path).unwrap();
        assert!(write_progress(&path, &tasks[0], "[RP.BA]", false).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\n- [ ] R3.5: [RP.BA] fix\n"
        );
        assert!(write_progress(&path, &tasks[0], "[RP.BA!]", true).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# T\n- [x] R3.5: [RP.BA!] fix\n"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn edit_task_preserves_r_id() {
        assert_eq!(
            edit_task("- [ ] R3.5: old\n", "R3.5", "new", None),
            Ok("- [ ] R3.5: new\n".to_string())
        );
    }

    #[test]
    fn remove_text_removes_r_line_and_renumbers() {
        let text = "- [ ] T1.1: a\n- [ ] R1.2: b\n- [ ] T1.3: c\n";
        assert_eq!(
            remove_text(text, "R1.2", None).unwrap(),
            "- [ ] T1.1: a\n- [ ] T1.2: c\n"
        );
    }

    #[test]
    fn find_pending_finds_r_tasks() {
        let text = "- [ ] T1.1: a\n- [ ] R1.2: b\n- [x] T1.3: c\n";
        assert_eq!(find_pending(text, "R1.2", None), Ok(1));
    }

    #[test]
    fn move_task_preserves_r_prefix() {
        let text = "- [ ] T1.1: a\n- [ ] R1.2: b\n";
        let result = move_task(text, "R1.2", MoveDirection::Up, None).unwrap();
        assert_eq!(result.id, "R1.1");
        assert!(result.text.contains("- [ ] R1.1: b"));
        assert!(result.text.contains("- [ ] T1.2: a"));
    }

    #[test]
    fn indent_task_preserves_r_prefix() {
        let text = "## P1\n- [ ] T1.1: a\n## P2\n- [ ] R2.2: d\n";
        let result = indent_task(text, "R2.2", None).unwrap();
        assert_eq!(result.id, "R1.2");
        assert!(result.text.contains("- [ ] R1.2: d"));
    }

    #[test]
    fn outdent_task_preserves_r_prefix() {
        let text = "## P1\n- [ ] T1.1: a\n- [ ] R1.2: b\n## P2\n- [ ] T2.1: c\n";
        let result = outdent_task(text, "R1.2", None).unwrap();
        assert_eq!(result.id, "R2.1");
        assert!(result.text.contains("- [ ] T1.1: a"));
        assert!(result.text.contains("- [ ] R2.1: b"));
        assert!(result.text.contains("## P2"));
        assert!(result.text.contains("- [ ] T3.1: c"));
    }

    #[test]
    fn changed_beyond_injected_no_change() {
        let before = "- [ ] T1.1: a\n";
        assert!(!changed_beyond_injected(before, before, &[]));
    }

    #[test]
    fn changed_beyond_injected_starts_with_before() {
        let before = "- [ ] T1.1: a\n";
        let after = "- [ ] T1.1: a\n- [ ] T2.1: b\n";
        assert!(changed_beyond_injected(before, after, &[]));
    }

    #[test]
    fn changed_beyond_injected_does_not_start_with_before() {
        let before = "- [ ] T1.1: a\n";
        let after = "- [ ] T2.1: b\n";
        assert!(changed_beyond_injected(before, after, &[]));
    }

    #[test]
    fn changed_beyond_injected_injected_chunk_removed() {
        let before = "- [ ] T1.1: a\n";
        let injected = vec!["- [ ] T2.1: b\n".to_string()];
        let after = format!("{before}- [ ] T2.1: b\n");
        assert!(!changed_beyond_injected(before, &after, &injected));
    }

    #[test]
    fn changed_beyond_injected_injected_chunk_removed_with_extra() {
        let before = "- [ ] T1.1: a\n";
        let injected = vec!["- [ ] T2.1: b\n".to_string()];
        let after = format!("{before}- [ ] T2.1: b\n- [ ] T3.1: c\n");
        assert!(changed_beyond_injected(before, &after, &injected));
    }

    #[test]
    fn changed_beyond_injected_kept_injected_chunk() {
        let before = "- [ ] T1.1: a\n- [ ] T2.1: b\n";
        let injected = vec!["- [ ] T2.1: b\n".to_string()];
        let after = "- [ ] T1.1: a\n- [ ] T2.1: b\n";
        assert!(!changed_beyond_injected(before, after, &injected));
    }
}
