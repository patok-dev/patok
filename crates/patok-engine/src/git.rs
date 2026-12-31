//! Git operations through the `git` CLI.
//! Explicit argument vectors, never a shell string; user config, hooks and signing apply.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

const FOOTER: &str = "Automated by: patok";
const SUBJECT_LIMIT: usize = 72;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitKind {
    /// Validated work.
    Feat,
    /// Work that did not validate, committed to preserve progress.
    Wip,
}

/// A new commit made by [`Git::commit_all`]: the short SHA for display and
/// the full SHA for the open-group record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    /// The new commit's short SHA, for display.
    pub short: String,
    /// The new commit's full SHA, for the open-group record.
    pub full: String,
}

pub struct Git {
    dir: PathBuf,
}

impl Git {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    async fn run(&self, args: &[&str]) -> Option<std::process::Output> {
        Command::new("git")
            .args(args)
            .current_dir(&self.dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| tracing::warn!("git {args:?} could not run: {e}"))
            .ok()
    }

    async fn succeeds(&self, args: &[&str]) -> bool {
        self.run(args).await.is_some_and(|o| o.status.success())
    }

    /// The current HEAD's SHA as formatted by `args` (for example
    /// `&["--short", "HEAD"]`), or `None` when the read fails or prints
    /// nothing.
    async fn rev_parse(&self, args: &[&str]) -> Option<String> {
        let mut command = vec!["rev-parse"];
        command.extend_from_slice(args);
        let out = self.run(&command).await?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|sha| !sha.is_empty())
    }

    pub async fn is_repo(&self) -> bool {
        self.succeeds(&["rev-parse", "--is-inside-work-tree"]).await
    }

    /// Pushes HEAD to `remote` (`git push <remote> HEAD`). The error is git's
    /// trimmed stderr (or the exit status when stderr is empty), for display.
    pub async fn push(&self, remote: &str) -> Result<(), String> {
        if remote.starts_with('-') {
            return Err(format!("{remote:?} is not a remote name"));
        }
        let out = self
            .run(&["push", remote, "HEAD"])
            .await
            .ok_or_else(|| "git could not run".to_string())?;
        if out.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("git push exited with {}", out.status)
        } else {
            stderr
        })
    }

    /// The current HEAD's short SHA, or `None` outside a repository.
    #[cfg(test)]
    pub(crate) async fn head_sha(&self) -> Option<String> {
        self.rev_parse(&["--short", "HEAD"]).await
    }

    /// The current HEAD's full SHA, or `None` outside a repository.
    pub async fn head_full_sha(&self) -> Option<String> {
        self.rev_parse(&["HEAD"]).await
    }

    /// Whether `ancestor` is an ancestor of `descendant`, built on
    /// `git merge-base --is-ancestor`: false when the command fails -- a
    /// non-ancestor pair, a missing SHA, or no repository.
    pub async fn is_ancestor(&self, ancestor: &str, descendant: &str) -> bool {
        self.succeeds(&["merge-base", "--is-ancestor", ancestor, descendant])
            .await
    }

    /// The changed files of the working tree: the `git status --porcelain` names, plus, when `base` is
    /// given, the names that differ from it -- so a groupwise review's changed set
    /// spans every commit of the group. Returns an empty vector outside a
    /// repository.
    pub async fn changed_files(&self, base: Option<&str>) -> Vec<String> {
        let mut files = Vec::new();
        if let Some(out) = self.run(&["status", "--porcelain"]).await {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(name) = porcelain_name(line) {
                    files.push(name);
                }
            }
        }
        if let Some(base) = base {
            let args = ["diff", "--name-only", base];
            if let Some(out) = self.run(&args).await {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let name = line.trim().to_string();
                    if !name.is_empty() {
                        files.push(name);
                    }
                }
            }
        }
        files.sort();
        files.dedup();
        files
    }

    /// The diff of the work under review: against `base` when given (a groupwise
    /// review spans every commit of its group), otherwise `HEAD`. Empty outside
    /// a repository; untracked files do not appear in a diff.
    pub async fn diff(&self, base: Option<&str>) -> String {
        let target = base.unwrap_or("HEAD");
        match self.run(&["diff", "--no-color", target]).await {
            Some(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
            None => String::new(),
        }
    }

    /// Stages everything and commits, keeping every `exclude` glob out of the
    /// staging set -- the second guard behind the startup sweep that keeps
    /// an atomic write's orphaned temp files (item 2 of
    /// docs/private/structure-review-followup.md) out of a commit. Returns
    /// the new commit's short SHA (for display) and full SHA (for the
    /// open-group record), or `None` when nothing was committed: not a
    /// repository, nothing staged, or the commit failed. All three are
    /// normal outcomes, not errors (Part I, 9.1).
    pub async fn commit_all(
        &self,
        kind: CommitKind,
        description: &str,
        exclude: &[&str],
    ) -> Option<Commit> {
        if !self.is_repo().await {
            return None;
        }
        if !self
            .succeeds(&["rev-parse", "--verify", "-q", "HEAD"])
            .await
            && !self
                .succeeds(&[
                    "commit",
                    "--allow-empty",
                    "-m",
                    "chore: initial commit",
                    "-m",
                    FOOTER,
                ])
                .await
        {
            return None;
        }
        let mut add = vec!["add".to_string(), "-A".to_string()];
        if !exclude.is_empty() {
            // `:/` (the repository top) keeps staging as wide as the bare
            // `add -A` even when `dir` is a repository subdirectory; each
            // glob is excluded from that set.
            add.extend(["--".to_string(), ":/".to_string()]);
            add.extend(exclude.iter().map(|glob| format!(":(exclude){glob}")));
        }
        let add: Vec<&str> = add.iter().map(String::as_str).collect();
        if !self.succeeds(&add).await {
            return None;
        }
        // Exit status 1 means there are staged changes.
        if self.succeeds(&["diff", "--cached", "--quiet"]).await {
            return None;
        }
        let (label, body) = match kind {
            CommitKind::Feat => (
                "feat",
                "Implemented and validated by autonomous build loop.",
            ),
            CommitKind::Wip => (
                "WIP",
                "Validation did not pass. Committing to preserve progress.",
            ),
        };
        let description: String = description.chars().take(SUBJECT_LIMIT).collect();
        let subject = format!("{label}: {description}");
        if !self
            .succeeds(&["commit", "-m", &subject, "-m", body, "-m", FOOTER])
            .await
        {
            return None;
        }
        let full = self.rev_parse(&["HEAD"]).await?;
        let short = self.rev_parse(&["--short", "HEAD"]).await?;
        Some(Commit { full, short })
    }
}

/// The file name of one `git status --porcelain` line: the name after the
/// two-column status, taking the new side of a rename (`R  old -> new`).
fn porcelain_name(line: &str) -> Option<String> {
    let name = line.get(3..)?;
    let name = name.rsplit(" -> ").next().unwrap_or(name);
    let name = name.trim_matches('"');
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub async fn init_repo(dir: &Path) {
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Test"],
            &["config", "user.email", "test@example.com"],
            &["config", "commit.gpgsign", "false"],
        ] {
            assert!(Git::new(dir).succeeds(args).await);
        }
    }

    #[tokio::test]
    async fn commits_with_convention_and_adds_initial_commit() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let git = Git::new(dir.path());
        let commit = git
            .commit_all(CommitKind::Feat, "do the thing", &[])
            .await
            .unwrap();
        assert!(!commit.short.is_empty());
        assert!(commit.full.starts_with(&commit.short), "{}", commit.full);
        assert_eq!(Some(commit.full.clone()), git.head_full_sha().await);
        let log = git.run(&["log", "--format=%s%n%b---", "-2"]).await.unwrap();
        let log = String::from_utf8_lossy(&log.stdout).to_string();
        assert!(log.contains("feat: do the thing"), "{log}");
        assert!(log.contains("Implemented and validated by autonomous build loop."));
        assert!(log.contains("Automated by: patok"));
        assert!(log.contains("chore: initial commit"));
    }

    #[tokio::test]
    async fn push_updates_a_bare_remote() {
        let dir = tempfile::tempdir().unwrap();
        let bare = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        let git = Git::new(dir.path());
        assert!(
            Git::new(bare.path())
                .succeeds(&["init", "-q", "--bare", "-b", "main"])
                .await
        );
        let url = bare.path().to_str().unwrap();
        assert!(git.succeeds(&["remote", "add", "origin", url]).await);
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git.commit_all(CommitKind::Feat, "do the thing", &[])
            .await
            .unwrap();
        assert_eq!(git.push("origin").await, Ok(()));
        let remote_head = Git::new(bare.path()).rev_parse(&["main"]).await;
        assert_eq!(remote_head, git.head_full_sha().await);
    }

    #[tokio::test]
    async fn push_to_a_missing_remote_returns_gits_error() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        let git = Git::new(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git.commit_all(CommitKind::Feat, "do the thing", &[])
            .await
            .unwrap();
        let err = git.push("nowhere").await.unwrap_err();
        assert!(err.contains("nowhere"), "{err}");
        assert!(git.push("-x").await.is_err());
    }

    #[tokio::test]
    async fn full_sha_and_is_ancestor_walk_a_linear_history() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let git = Git::new(dir.path());
        assert!(git.head_full_sha().await.is_none(), "no commit yet");
        git.commit_all(CommitKind::Feat, "first", &[]).await;
        let base = git.head_full_sha().await.unwrap();
        std::fs::write(dir.path().join("b.txt"), "b").unwrap();
        git.commit_all(CommitKind::Wip, "second", &[]).await;
        let head = git.head_full_sha().await.unwrap();
        for sha in [&base, &head] {
            assert_eq!(sha.len(), 40, "a full SHA is 40 hex chars: {sha}");
            assert!(
                sha.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "{sha}"
            );
        }
        assert_ne!(base, head);
        let short = git.head_sha().await.unwrap();
        assert!(head.starts_with(&short), "{head} vs {short}");
        assert!(git.is_ancestor(&base, &head).await);
        assert!(
            !git.is_ancestor(&head, &base).await,
            "the newer commit is not an ancestor of the older one"
        );
    }

    #[tokio::test]
    async fn is_ancestor_false_for_a_missing_sha_and_a_non_repo() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let git = Git::new(dir.path());
        git.commit_all(CommitKind::Feat, "first", &[]).await;
        let missing = "0".repeat(40);
        assert!(!git.is_ancestor(&missing, "HEAD").await);
        assert!(!git.is_ancestor("HEAD", &missing).await);
        let outside = tempfile::tempdir().unwrap();
        assert!(
            !Git::new(outside.path()).is_ancestor("HEAD", "HEAD").await,
            "no repository"
        );
    }

    #[tokio::test]
    async fn wip_subject_is_truncated_and_nothing_staged_is_not_committed() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        let git = Git::new(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let long = "x".repeat(100);
        assert!(git.commit_all(CommitKind::Wip, &long, &[]).await.is_some());
        let subject = git.run(&["log", "-1", "--format=%s"]).await.unwrap();
        let subject = String::from_utf8_lossy(&subject.stdout).trim().to_string();
        assert_eq!(subject, format!("WIP: {}", "x".repeat(72)));
        assert!(
            git.commit_all(CommitKind::Feat, "nothing changed", &[])
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn head_sha_reads_the_current_commit() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        let git = Git::new(dir.path());
        assert!(git.head_sha().await.is_none(), "no commit yet");
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git.commit_all(CommitKind::Feat, "first", &[]).await;
        let sha = git.head_sha().await.unwrap();
        assert!(!sha.is_empty());
    }

    #[tokio::test]
    async fn changed_files_list_working_tree_and_base_names() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let git = Git::new(dir.path());
        git.commit_all(CommitKind::Feat, "initial", &[]).await;
        // Uncommitted changes: a modified tracked file and a new untracked one.
        std::fs::write(dir.path().join("a.txt"), "changed").unwrap();
        std::fs::write(dir.path().join("b.txt"), "b").unwrap();
        assert_eq!(
            git.changed_files(None).await,
            vec!["a.txt".to_string(), "b.txt".to_string()]
        );
        // A base spanning several commits: the diff names join the set.
        let base = git.head_sha().await.unwrap();
        std::fs::write(dir.path().join("c.txt"), "c").unwrap();
        git.commit_all(CommitKind::Feat, "second", &[]).await;
        std::fs::write(dir.path().join("d.txt"), "d").unwrap();
        git.commit_all(CommitKind::Feat, "third", &[]).await;
        let files = git.changed_files(Some(&base)).await;
        assert!(files.contains(&"c.txt".to_string()), "{files:?}");
        assert!(files.contains(&"d.txt".to_string()), "{files:?}");
        assert!(files.contains(&"a.txt".to_string()), "{files:?}");
        // A clean tree against HEAD is empty.
        git.commit_all(CommitKind::Feat, "fourth", &[]).await;
        assert!(git.changed_files(None).await.is_empty());
    }

    #[tokio::test]
    async fn diff_spans_a_base_and_the_working_tree() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let git = Git::new(dir.path());
        git.commit_all(CommitKind::Feat, "initial", &[]).await;
        let base = git.head_sha().await.unwrap();
        // A committed change since the base appears in the base diff.
        std::fs::write(dir.path().join("b.txt"), "committed later").unwrap();
        git.commit_all(CommitKind::Feat, "second", &[]).await;
        // An uncommitted change appears against both bases.
        std::fs::write(dir.path().join("c.txt"), "working tree").unwrap();
        let diff = git.diff(Some(&base)).await;
        assert!(diff.contains("b.txt"), "{diff}");
        let diff = git.diff(None).await;
        assert!(
            !diff.contains("b.txt"),
            "HEAD diff holds only uncommitted work"
        );
    }

    #[tokio::test]
    async fn non_repo_has_no_changed_files_or_diff() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        let git = Git::new(dir.path());
        assert!(git.changed_files(None).await.is_empty());
        assert!(git.diff(None).await.is_empty());
        assert_eq!(
            porcelain_name("?? \"quoted name.txt\""),
            Some("quoted name.txt".into())
        );
        assert_eq!(
            porcelain_name("R  old.txt -> new.txt"),
            Some("new.txt".into())
        );
        assert_eq!(
            porcelain_name(" M modified.txt"),
            Some("modified.txt".into())
        );
    }

    #[tokio::test]
    async fn non_repo_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        assert!(
            Git::new(dir.path())
                .commit_all(CommitKind::Feat, "x", &[])
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_excluded_pattern_is_never_committed() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path()).await;
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        // An orphaned temp file of an atomic write, planted next to the task file.
        std::fs::write(dir.path().join(".TASKS.md.123.tmp"), "orphan").unwrap();
        let git = Git::new(dir.path());
        let commit = git
            .commit_all(CommitKind::Feat, "x", &[".TASKS.md.*.tmp"])
            .await
            .unwrap();
        assert!(!commit.short.is_empty());
        let tree = git.run(&["ls-tree", "--name-only", "HEAD"]).await.unwrap();
        let tree = String::from_utf8_lossy(&tree.stdout).to_string();
        assert!(tree.contains("a.txt"), "{tree}");
        assert!(!tree.contains(".TASKS.md.123.tmp"), "{tree}");
        // Excluded from staging, not deleted from the working tree.
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".TASKS.md.123.tmp")).unwrap(),
            "orphan"
        );
    }
}
