//! History writer for session and task logging.
//!
//! This module implements the `HistoryWriter` that consumes `EngineEvent`s and
//! session/task markers from an unbounded mpsc channel, uses `Pane` merging to
//! turn streamed deltas into lines, and writes `output.log` (all lines),
//! `orchestrator.log` (orchestrator-origin lines only), and `events.jsonl`
//! (raw events) to the active task directory when a task is open, otherwise
//! to the session directory.
//!
//! Write coalescing (D32.1): `events.jsonl` is appended for each event as it
//! arrives. The two logs are rewritten at most once every [`FLUSH_INTERVAL`],
//! and only the log whose pane changed since the last write. Pending lines
//! are flushed before every session or task marker and when the message
//! channel closes, so a stream that goes quiet still reaches disk.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use patok_core::event::EngineEvent;
use patok_core::output::{DEFAULT_OUTPUT_LIMIT, LineOrigin, OutLine, Pane};
use patok_core::settings::SettingValue;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// How long the writer waits before rewriting a changed log (D32.1). The
/// deadline is armed by the first unwritten change and is not pushed back
/// by later ones, so a continuous stream is written at most this often.
const FLUSH_INTERVAL: Duration = Duration::from_millis(500);

/// Messages sent to the history writer.
#[derive(Debug, Clone)]
pub enum HistoryMsg {
    /// An engine event to process.
    Event(EngineEvent),
    /// A session has opened.
    SessionOpen { path: PathBuf },
    /// A session has closed.
    SessionClose,
    /// A task has opened.
    TaskOpen { path: PathBuf },
    /// A task has closed.
    TaskClose,
}

/// The history writer: a tokio task that consumes history messages and writes
/// log files to the appropriate session or task directory.
pub struct HistoryWriter {
    /// Receiver for history messages.
    receiver: mpsc::UnboundedReceiver<HistoryMsg>,
    /// Current session path.
    session_path: Option<PathBuf>,
    /// Current task path (when inside a task).
    task_path: Option<PathBuf>,
    /// Pane for accumulating output lines.
    output_pane: Pane,
    /// Pane for accumulating orchestrator-only lines.
    orchestrator_pane: Pane,
    /// The line limit both panes keep (T31.1); kept across sessions and
    /// updated live by a `ConfigChanged` for `output_line_limit`.
    line_limit: usize,
    /// The output pane has lines not yet written to disk (D32.1).
    output_dirty: bool,
    /// The orchestrator pane has lines not yet written to disk (D32.1).
    orchestrator_dirty: bool,
    /// The current directory changed since the last event (D32.1); the next
    /// event marks both panes dirty so both logs are rewritten into the new
    /// directory, as the previous write-every-event behaviour did.
    dir_changed: bool,
}

impl HistoryWriter {
    /// Creates a new HistoryWriter with the given receiver.
    pub fn new(receiver: mpsc::UnboundedReceiver<HistoryMsg>) -> Self {
        Self {
            receiver,
            session_path: None,
            task_path: None,
            output_pane: Pane::default(),
            orchestrator_pane: Pane::default(),
            line_limit: DEFAULT_OUTPUT_LIMIT,
            output_dirty: false,
            orchestrator_dirty: false,
            dir_changed: false,
        }
    }

    /// Sets the line limit both panes keep (T31.1), at least one line.
    pub fn with_line_limit(mut self, limit: usize) -> Self {
        self.line_limit = limit.max(1);
        self.output_pane.set_limit(self.line_limit);
        self.orchestrator_pane.set_limit(self.line_limit);
        self
    }

    /// Creates a new HistoryWriter with its own channel.
    #[allow(dead_code)]
    pub fn with_channel() -> (Self, mpsc::UnboundedSender<HistoryMsg>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self::new(receiver), sender)
    }

    /// Returns the current directory for writing files: the task directory if
    /// a task is open, otherwise the session directory.
    fn current_dir(&self) -> Option<&Path> {
        self.task_path.as_deref().or(self.session_path.as_deref())
    }

    /// A cheap fingerprint of a pane's written state: the eviction count,
    /// the line count, and the length of the last line's text (D32.1). Every
    /// way the writer changes a pane -- a push, a push with eviction, an
    /// append to the open line, a `set_limit` trim -- changes at least one
    /// of these, while a delta that only fills a slot's `partial` buffer
    /// changes none and dirties nothing.
    fn pane_state(pane: &Pane) -> (usize, usize, usize) {
        (
            pane.evicted(),
            pane.lines.len(),
            pane.lines.back().map_or(0, |line| line.text.len()),
        )
    }

    /// Processes an event by applying it to both panes and marking the
    /// changed panes dirty; the run loop's flush writes them to disk.
    fn process_event(&mut self, event: EngineEvent) {
        // Fingerprints before anything changes, so a difference afterwards
        // means this event (or the limit re-cap below) changed what reaches
        // disk.
        let output_before = Self::pane_state(&self.output_pane);
        let orchestrator_before = Self::pane_state(&self.orchestrator_pane);

        // T31.1: a live `output_line_limit` change re-caps both panes before
        // the event's own lines are applied.
        if let EngineEvent::ConfigChanged { field, value, .. } = &event
            && field == "output_line_limit"
            && let SettingValue::Uint(limit) = value
        {
            self.line_limit = usize::try_from(*limit).unwrap_or(usize::MAX).max(1);
            self.output_pane.set_limit(self.line_limit);
            self.orchestrator_pane.set_limit(self.line_limit);
        }

        // Apply the event to both panes
        let open = self.output_pane.is_open();
        let event_lines = patok_core::output::event_lines(&event, open);

        // Copy orchestrator-origin lines to orchestrator pane before apply consumes them
        for line in &event_lines.lines {
            if line.origin == LineOrigin::Orchestrator {
                self.orchestrator_pane.push(line.clone());
            }
        }

        // Use Pane::apply which handles per-slot buffering and labelling
        self.output_pane.apply(event_lines);

        if Self::pane_state(&self.output_pane) != output_before {
            self.output_dirty = true;
        }
        if Self::pane_state(&self.orchestrator_pane) != orchestrator_before {
            self.orchestrator_dirty = true;
        }

        // A directory switch rewrites both panes into the new directory on
        // the next flush, even when this event added no lines, matching the
        // previous write-every-event behaviour.
        if self.dir_changed {
            self.output_dirty = true;
            self.orchestrator_dirty = true;
            self.dir_changed = false;
        }

        // Write raw event to events.jsonl
        self.write_event(&event);
    }

    /// Writes the dirty panes to their log files in the current directory
    /// (D32.1). Each log is written only when its pane changed since the
    /// last flush and is non-empty. Both dirty flags are cleared every
    /// time, including when there is no directory or a write fails; errors
    /// stay ignored, and a failed write is not retried in a loop.
    fn flush(&mut self) {
        if let Some(dir) = self.current_dir() {
            if self.output_dirty && !self.output_pane.lines.is_empty() {
                let path = dir.join("output.log");
                let content = Self::format_lines(&self.output_pane.lines);
                let _ = std::fs::write(&path, content);
            }
            if self.orchestrator_dirty && !self.orchestrator_pane.lines.is_empty() {
                let path = dir.join("orchestrator.log");
                let content = Self::format_lines(&self.orchestrator_pane.lines);
                let _ = std::fs::write(&path, content);
            }
        }
        self.output_dirty = false;
        self.orchestrator_dirty = false;
    }

    /// Formats a collection of lines as a single string with newlines.
    fn format_lines(lines: &VecDeque<OutLine>) -> String {
        lines
            .iter()
            .map(|line| line.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Writes a raw event to events.jsonl.
    fn write_event(&self, event: &EngineEvent) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let path = dir.join("events.jsonl");
        let json = serde_json::to_string(event).unwrap_or_default();
        // Append to file
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = std::io::Write::write_all(&mut file, json.as_bytes());
            let _ = std::io::Write::write_all(&mut file, b"\n");
        }
    }

    /// Handles a SessionOpen message. Flushes pending lines into the old
    /// directory first, before the path change and the pane reset.
    fn handle_session_open(&mut self, path: PathBuf) {
        self.flush();
        self.session_path = Some(path);
        self.task_path = None;
        // Reset panes when session opens, keeping the configured line limit.
        self.output_pane = Pane::with_limit(self.line_limit);
        self.orchestrator_pane = Pane::with_limit(self.line_limit);
    }

    /// Handles a SessionClose message, flushing pending lines first.
    fn handle_session_close(&mut self) {
        self.flush();
        self.session_path = None;
        self.task_path = None;
    }

    /// Handles a TaskOpen message, flushing pending lines into the old
    /// directory first.
    fn handle_task_open(&mut self, path: PathBuf) {
        self.flush();
        self.task_path = Some(path);
        self.dir_changed = true;
    }

    /// Handles a TaskClose message, flushing pending lines into the task
    /// directory first.
    fn handle_task_close(&mut self) {
        self.flush();
        self.task_path = None;
        self.dir_changed = true;
    }

    /// Handles one history message.
    fn handle(&mut self, msg: HistoryMsg) {
        match msg {
            HistoryMsg::Event(event) => {
                self.process_event(event);
            }
            HistoryMsg::SessionOpen { path } => {
                self.handle_session_open(path);
            }
            HistoryMsg::SessionClose => {
                self.handle_session_close();
            }
            HistoryMsg::TaskOpen { path } => {
                self.handle_task_open(path);
            }
            HistoryMsg::TaskClose => {
                self.handle_task_close();
            }
        }
    }

    /// The main async run loop for the writer (D32.1).
    ///
    /// Messages are handled as they arrive, but the logs are rewritten at
    /// most once per [`FLUSH_INTERVAL`]: the first unwritten change arms a
    /// deadline that later changes do not push back, the timer flushes when
    /// it fires, and markers and channel close flush synchronously. Queued
    /// messages drain between timer ticks, so a burst costs one write.
    pub async fn run(mut self) {
        let mut deadline: Option<Instant> = None;
        loop {
            tokio::select! {
                // Timer first, so a continuous stream cannot starve it.
                biased;
                () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)),
                    if deadline.is_some() =>
                {
                    self.flush();
                    deadline = None;
                }
                msg = self.receiver.recv() => {
                    let Some(msg) = msg else { break };
                    self.handle(msg);
                    if self.output_dirty || self.orchestrator_dirty {
                        deadline.get_or_insert_with(|| Instant::now() + FLUSH_INTERVAL);
                    } else {
                        deadline = None;
                    }
                }
            }
        }
        // Channel closed: flush anything still pending.
        self.flush();
    }
}
