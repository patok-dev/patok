//! Supervision of a provider CLI subprocess: line streaming, transcript, timeouts, cancellation.
//! Shared by every CLI-backed provider. No PTY layer.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use patok_core::event::AgentEvent;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::{ExitKind, ProviderError, SessionRequest, SessionResult};

/// What a CLI-specific parser makes of one stdout line.
pub struct Parsed {
    pub events: Vec<AgentEvent>,
    /// The line was valid JSON; such lines count as progress even without a visible event, so
    /// thinking-only turns are not killed.
    pub json: bool,
}

pub trait LineParser: Send {
    fn parse_line(&mut self, line: &str) -> Parsed;

    /// Whether any line so far reported a rate limit (provider-specific shape).
    fn rate_limited(&self) -> bool {
        false
    }
}

pub struct ProcessSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(&'static str, &'static str)>,
    /// Written to the child's stdin. `run` then closes it; `exchange` keeps it open until the
    /// answer arrives.
    pub stdin: String,
}

enum Line {
    Out(String),
    Err(String),
}

const POLL: Duration = Duration::from_millis(500);

/// The failure message of a session cancelled by shutdown; the mock provider
/// reports the same wording.
pub(crate) const CANCELLED_BY_SHUTDOWN: &str = "cancelled by shutdown";

/// The failure message of a CLI process that exited unsuccessfully.
pub(crate) fn agent_exited_unsuccessfully(provider: &str) -> String {
    format!("Agent {provider} exited unsuccessfully")
}

/// The failure message of an agent killed after `secs` without progress.
pub(crate) fn timed_out_without_progress(secs: u64) -> String {
    format!("timed out after {secs} s without progress")
}

/// The failure message of an agent killed after the hard limit of four times
/// the `secs` idle timeout.
pub(crate) fn timed_out_total_runtime(secs: u64) -> String {
    format!("timed out after {} s total runtime", secs * 4)
}

pub async fn run(
    spec: ProcessSpec,
    request: &SessionRequest,
    mut parser: impl LineParser,
    provider: &str,
    model: &str,
) -> Result<SessionResult, ProviderError> {
    // Create parent directory if it doesn't exist
    if let Some(parent) = request.raw_log_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ProviderError::Log {
            path: request.raw_log_path.clone(),
            source,
        })?;
    }
    let mut log = tokio::fs::File::create(&request.raw_log_path)
        .await
        .map_err(|source| ProviderError::Log {
            path: request.raw_log_path.clone(),
            source,
        })?;

    let mut child = spawn(&spec, &request.project_dir)?;
    let pid = child.id();
    if let Some(mut stdin) = child.stdin.take() {
        // A child that exits before reading its prompt shows up as a failed session below.
        let _ = stdin.write_all(spec.stdin.as_bytes()).await;
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    spawn_reader(child.stdout.take().expect("piped"), tx.clone(), Line::Out);
    spawn_reader(child.stderr.take().expect("piped"), tx, Line::Err);

    let started = Instant::now();
    let mut last_progress = started;
    let idle = request.idle_timeout;
    let mut tick = tokio::time::interval(POLL);
    let mut exit: Option<(ExitKind, Option<String>)> = None;
    let mut status = None;

    loop {
        tokio::select! {
            line = rx.recv() => match line {
                Some(Line::Out(text)) => {
                    write_log(&mut log, &text).await;
                    let parsed = parser.parse_line(&text);
                    if parsed.json || !parsed.events.is_empty() {
                        last_progress = Instant::now();
                    }
                    for event in parsed.events {
                        let _ = request.events.send(event);
                    }
                }
                Some(Line::Err(text)) => {
                    write_log(&mut log, &text).await;
                    let _ = request.events.send(AgentEvent::Stderr { text });
                }
                None => break,
            },
            waited = child.wait(), if status.is_none() => {
                // The pipes close with the process; keep looping until both readers drained.
                status = Some(waited);
            }
            () = request.cancel.cancelled(), if exit.is_none() => {
                exit = Some((ExitKind::Cancelled, Some(CANCELLED_BY_SHUTDOWN.into())));
                kill(&mut child, pid).await;
            }
            _ = tick.tick(), if exit.is_none() => {
                let secs = idle.as_secs();
                if last_progress.elapsed() >= idle {
                    exit = Some((ExitKind::TimedOut, Some(timed_out_without_progress(secs))));
                } else if started.elapsed() >= idle * 4 {
                    exit = Some((ExitKind::TimedOut, Some(timed_out_total_runtime(secs))));
                }
                if exit.is_some() {
                    kill(&mut child, pid).await;
                }
            }
        }
    }
    let _ = log.flush().await;

    let (exit, failure) = match exit {
        Some(pair) => pair,
        None => match status {
            Some(Ok(s)) if s.success() => (ExitKind::Completed, None),
            _ => match child.wait().await {
                Ok(s) if s.success() => (ExitKind::Completed, None),
                _ => (
                    ExitKind::Failed,
                    Some(agent_exited_unsuccessfully(provider)),
                ),
            },
        },
    };
    Ok(SessionResult {
        success: exit == ExitKind::Completed,
        exit,
        failure,
        log_path: Some(request.raw_log_path.clone()),
        provider: provider.to_string(),
        model: model.to_string(),
        rate_limited: parser.rate_limited(),
    })
}

fn spawn(spec: &ProcessSpec, cwd: &Path) -> Result<Child, ProviderError> {
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Own process group so the whole tree can be signalled; also reaps the child if the
        // engine task is dropped.
        .process_group(0)
        .kill_on_drop(true);
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    command.spawn().map_err(|source| {
        let cli = spec.program.clone();
        if source.kind() == std::io::ErrorKind::NotFound {
            ProviderError::CliNotFound { cli }
        } else {
            ProviderError::Spawn { cli, source }
        }
    })
}

/// A one-shot request/answer exchange with a CLI, used for model discovery. Spawns `spec` in
/// `cwd` and writes `spec.stdin`, keeping stdin open. Each stdout line goes to `answer` until it
/// returns `Some`; then the process group is killed and the answer is returned. `Ok(None)`
/// when stdout ends first. Output is never logged (it may carry account data). Stderr is
/// drained and discarded so the child cannot block on a full pipe. Dropping the future (a
/// caller's timeout or cancellation) kills the child through `kill_on_drop`.
pub(crate) async fn exchange<T>(
    spec: &ProcessSpec,
    cwd: &Path,
    mut answer: impl FnMut(&str) -> Option<T>,
) -> Result<Option<T>, ProviderError> {
    let mut child = spawn(spec, cwd)?;
    let pid = child.id();
    // Held until the end: dropping it would close the pipe the CLI is waiting on.
    let mut stdin = child.stdin.take().expect("piped");
    // A child that exits before reading shows up as no answer below.
    let _ = stdin.write_all(spec.stdin.as_bytes()).await;

    let stderr = child.stderr.take().expect("piped");
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(_)) = lines.next_line().await {}
    });

    // Read in this future (not a spawned task) so dropping it also stops the reads.
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    let mut found = None;
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(t) = answer(&line) {
            found = Some(t);
            break;
        }
    }
    kill(&mut child, pid).await;
    let _ = child.wait().await;
    drop(stdin);
    Ok(found)
}

/// Runs `spec` in `cwd` to completion and returns the exit code and the stderr
/// lines. Discovery that reads a harness's error output needs both (Vibe prints
/// its model list on stderr and exits 1), which `exchange` does not report.
/// stdout is drained and discarded in a spawned task so the child cannot block
/// on a full pipe; nothing is logged (the output may carry account data). stdin
/// is written and dropped at once so a `-p` prompt cannot block on an open
/// pipe. After the child exits, its process group is killed so a leftover
/// grandchild cannot hold stderr open. Dropping the future kills the child
/// through `kill_on_drop`, so a caller's timeout works unchanged.
pub(crate) async fn exit_and_stderr(
    spec: &ProcessSpec,
    cwd: &Path,
) -> Result<(Option<i32>, Vec<String>), ProviderError> {
    let mut child = spawn(spec, cwd)?;
    let pid = child.id();
    if let Some(mut stdin) = child.stdin.take() {
        // Dropped at once: the pipe must not stay open for the child to wait on.
        let _ = stdin.write_all(spec.stdin.as_bytes()).await;
    }
    let stdout = child.stdout.take().expect("piped");
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(_)) = lines.next_line().await {}
    });
    let stderr = child.stderr.take().expect("piped");
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut collected = vec![];
        while let Ok(Some(line)) = lines.next_line().await {
            collected.push(line);
        }
        collected
    });
    let code = child.wait().await.ok().and_then(|status| status.code());
    // A grandchild still holding stderr open would keep the task below waiting.
    kill(&mut child, pid).await;
    let lines = stderr_task.await.unwrap_or_default();
    Ok((code, lines))
}

fn spawn_reader<R>(reader: R, tx: mpsc::UnboundedSender<Line>, wrap: fn(String) -> Line)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(wrap(line)).is_err() {
                break;
            }
        }
    });
}

/// Kills the child's whole process group (agents run tools as grandchildren), then the child.
async fn kill(child: &mut Child, pid: Option<u32>) {
    if let Some(pid) = pid {
        // No libc dependency or unsafe: signal the group through kill(1).
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.start_kill();
}

async fn write_log(log: &mut tokio::fs::File, line: &str) {
    // The transcript is best-effort once the session is running.
    let _ = log.write_all(line.as_bytes()).await;
    let _ = log.write_all(b"\n").await;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lines;
    impl LineParser for Lines {
        fn parse_line(&mut self, line: &str) -> Parsed {
            Parsed {
                events: vec![AgentEvent::Text { text: line.into() }],
                json: false,
            }
        }
    }

    /// Reports a rate limit once it has seen the line `limit`.
    #[derive(Default)]
    struct LimitSeen(bool);
    impl LineParser for LimitSeen {
        fn parse_line(&mut self, line: &str) -> Parsed {
            self.0 |= line == "limit";
            Parsed {
                events: vec![],
                json: false,
            }
        }
        fn rate_limited(&self) -> bool {
            self.0
        }
    }

    fn sh(script: &str) -> ProcessSpec {
        ProcessSpec {
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![],
            stdin: String::new(),
        }
    }

    fn request(
        dir: &Path,
        idle: Duration,
    ) -> (SessionRequest, mpsc::UnboundedReceiver<AgentEvent>) {
        let (mut request, rx) = crate::test_util::request("", None, &[]);
        request.project_dir = dir.to_path_buf();
        request.raw_log_path = dir.join("logs").join("T1.1-mock-raw.jsonl");
        request.idle_timeout = idle;
        (request, rx)
    }

    #[tokio::test]
    async fn the_parsers_rate_limit_flag_reaches_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let (request, _rx) = request(dir.path(), Duration::from_secs(30));
        let result = run(sh("echo limit"), &request, LimitSeen::default(), "sh", "m")
            .await
            .unwrap();
        assert!(result.rate_limited);
    }

    #[tokio::test]
    async fn streams_lines_logs_them_and_completes() {
        let dir = tempfile::tempdir().unwrap();
        let (request, mut rx) = request(dir.path(), Duration::from_secs(30));
        let result = run(
            sh("echo one; echo two >&2; echo three"),
            &request,
            Lines,
            "sh",
            "m",
        )
        .await
        .unwrap();
        assert_eq!(result.exit, ExitKind::Completed);
        assert!(result.success);
        assert!(!result.rate_limited);
        let mut texts = vec![];
        while let Ok(event) = rx.try_recv() {
            texts.push(format!("{event:?}"));
        }
        assert_eq!(texts.len(), 3, "{texts:?}");
        let log = std::fs::read_to_string(result.log_path.unwrap()).unwrap();
        assert!(log.contains("one") && log.contains("two") && log.contains("three"));
    }

    #[tokio::test]
    async fn nonzero_exit_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (request, _rx) = request(dir.path(), Duration::from_secs(30));
        let result = run(sh("exit 3"), &request, Lines, "sh", "").await.unwrap();
        assert_eq!(result.exit, ExitKind::Failed);
        assert_eq!(
            result.failure.as_deref(),
            Some("Agent sh exited unsuccessfully")
        );
    }

    #[tokio::test]
    async fn idle_timeout_kills_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let (request, _rx) = request(dir.path(), Duration::from_millis(600));
        let result = run(sh("sleep 30"), &request, Lines, "sh", "")
            .await
            .unwrap();
        assert_eq!(result.exit, ExitKind::TimedOut);
        assert_eq!(
            result.failure.as_deref(),
            Some("timed out after 0 s without progress")
        );
    }

    #[tokio::test]
    async fn cancellation_kills_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let (request, _rx) = request(dir.path(), Duration::from_secs(30));
        let cancel = request.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.cancel();
        });
        let result = run(sh("sleep 30"), &request, Lines, "sh", "")
            .await
            .unwrap();
        assert_eq!(result.exit, ExitKind::Cancelled);
        assert_eq!(result.failure.as_deref(), Some("cancelled by shutdown"));
    }

    #[tokio::test]
    async fn exchange_returns_the_answer_and_kills_the_process() {
        let spec = ProcessSpec {
            stdin: "ping\n".into(),
            ..sh(r#"read -r l; echo "got $l"; sleep 30"#)
        };
        let answer = tokio::time::timeout(
            Duration::from_secs(5),
            exchange(&spec, &std::env::temp_dir(), |line| {
                line.starts_with("got ").then(|| line.to_owned())
            }),
        )
        .await
        .expect("the process was killed, not waited on")
        .unwrap();
        assert_eq!(answer.as_deref(), Some("got ping"));
    }

    #[tokio::test]
    async fn exchange_is_none_when_output_ends_first() {
        let answer = exchange(&sh("echo a; echo b"), &std::env::temp_dir(), |_| None::<()>).await;
        assert!(matches!(answer, Ok(None)));
    }

    #[tokio::test]
    async fn exchange_reports_a_missing_cli() {
        let spec = ProcessSpec {
            program: "patok-no-such-cli".into(),
            ..sh("")
        };
        let err = exchange(&spec, &std::env::temp_dir(), |_| None::<()>)
            .await
            .unwrap_err();
        assert!(matches!(err, ProviderError::CliNotFound { .. }), "{err}");
    }

    #[tokio::test]
    async fn missing_cli_is_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let (request, _rx) = request(dir.path(), Duration::from_secs(1));
        let spec = ProcessSpec {
            program: "patok-no-such-cli".into(),
            ..sh("")
        };
        let err = run(spec, &request, Lines, "x", "").await.unwrap_err();
        assert!(matches!(err, ProviderError::CliNotFound { .. }), "{err}");
    }
}
