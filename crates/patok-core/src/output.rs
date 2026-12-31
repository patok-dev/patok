//! The output pane's lines and the event-to-line mapping, shared by the
//! shell and (T184.2) the engine's history writer: [`Pane`] keeps the lines
//! a run produced together with its streaming-line state, and [`event_lines`]
//! maps one engine event onto the lines it adds. Each line records its
//! origin -- orchestrator or agent -- because [`LineKind::Error`] is produced
//! by both an orchestrator [`Notice`](crate::event::EngineEvent::Notice) and
//! an agent's `Stderr`/`Error` events.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use crate::event::{AgentEvent, AgentSlot, EngineEvent, NoticeLevel, SessionOutcome, TaskOutcome};
use crate::settings::ApplyTiming;

/// Output lines kept per pane by default; older ones scroll off for good.
/// Every pane can carry its own limit through [`Pane::with_limit`] (T31.1).
pub const DEFAULT_OUTPUT_LIMIT: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Text,
    /// The agent's thinking; rendered as markdown in the thinking colour.
    Thinking,
    Tool,
    Result,
    Error,
    Notice,
    /// A status line, not agent content: the agent-started line (T78.1) and
    /// the finished-agent line naming the agent type and the session's
    /// duration (T42.1), in the heading colour (T96.1).
    Status,
    Heading,
}

/// Where an output line came from: the orchestrator (the engine's own
/// events and notices) or an agent's session output. [`LineKind::Error`] is
/// produced by both -- an orchestrator [`Notice`](crate::event::EngineEvent::Notice)
/// at [`NoticeLevel::Error`] and an agent's [`Stderr`](crate::event::AgentEvent::Stderr)
/// or [`Error`](crate::event::AgentEvent::Error) -- so the origin separates
/// them; `orchestrator.log` (T184.2) filters on it. Agent lines are Text,
/// Thinking, Tool, Result and agent Stderr/Error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineOrigin {
    Orchestrator,
    Agent,
}

/// One output line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutLine {
    pub kind: LineKind,
    /// Where the line came from; see [`LineOrigin`].
    pub origin: LineOrigin,
    pub text: String,
}

/// Agent output lines, with the streaming-line state deltas append to.
pub struct Pane {
    pub lines: VecDeque<OutLine>,
    /// Whether the last line is a streaming line that deltas append to.
    open: bool,
    /// Partial line buffers per slot for multi-agent streaming.
    /// Buffering exists because interleaved deltas from different agents
    /// would otherwise merge into one line. Headless output requires that
    /// only the last line ever grows, so we buffer deltas per slot and
    /// flush when a complete line is available.
    partial: BTreeMap<AgentSlot, String>,
    /// Number of lines evicted from the front due to the pane's line limit.
    evicted: usize,
    /// Output lines kept; older ones are evicted from the front (T31.1).
    limit: usize,
}

impl Default for Pane {
    fn default() -> Self {
        Self::with_limit(DEFAULT_OUTPUT_LIMIT)
    }
}

impl Pane {
    /// A pane keeping at most `limit` lines, at least one.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            open: false,
            partial: BTreeMap::new(),
            evicted: 0,
            limit: limit.max(1),
        }
    }

    /// The pane's line limit.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Sets the pane's line limit, at least one, trimming the oldest lines
    /// at once when the new limit is lower; each removed line counts as
    /// evicted.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.max(1);
        while self.lines.len() > self.limit {
            self.lines.pop_front();
            self.evicted += 1;
        }
    }
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Whether the last line is a streaming line that deltas append to; the
    /// open flag [`event_lines`] takes.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Returns the number of evicted lines.
    pub fn evicted(&self) -> usize {
        self.evicted
    }

    /// Pushes one completed line, closing the streaming line.
    pub fn push(&mut self, line: OutLine) {
        self.open = false;
        self.add(line);
    }

    fn add(&mut self, line: OutLine) {
        while self.lines.len() >= self.limit {
            self.lines.pop_front();
            self.evicted += 1;
        }
        self.lines.push_back(line);
    }

    /// Appends a streamed chunk to the current line, starting new lines at
    /// newlines; the lines it starts carry `origin`.
    pub fn append(&mut self, origin: LineOrigin, chunk: &str) {
        for (i, piece) in chunk.split('\n').enumerate() {
            if i > 0 {
                self.open = false;
            }
            if piece.is_empty() {
                continue;
            }
            match self.lines.back_mut() {
                Some(line) if self.open => line.text.push_str(piece),
                _ => self.add(OutLine {
                    kind: LineKind::Text,
                    origin,
                    text: piece.to_string(),
                }),
            }
            self.open = true;
        }
    }

    /// Applies event output to the pane, handling per-slot buffering for multi-agent execution.
    ///
    /// - `slot == None`: push the lines and call `append`, exactly as before (backward compatible).
    /// - `slot == Some`, delta: add it to `partial[slot]`, then push each completed line as a labelled
    ///   `LineKind::Text` line with `LineOrigin::Agent`.
    /// - `slot == Some`, lines: first flush `partial[slot]`. Then, for lines with `origin == Agent`,
    ///   split on `\n` and push each piece with the label. Empty pieces are kept for
    ///   `LineKind::Notice` lines (a prompt's blank lines, T12.1, show as a labelled
    ///   blank row) and skipped for every other kind. `Orchestrator`-origin lines
    ///   (started and finished status) already name the agent, so push them unprefixed.
    pub fn apply(&mut self, out: EventLines) {
        let slot = out.slot;

        match slot {
            None => {
                // Original behavior: push lines and append delta
                for line in out.lines {
                    self.push(line);
                }
                if let Some(chunk) = out.append {
                    self.append(LineOrigin::Agent, &chunk);
                }
            }
            Some(slot) => {
                // Multi-agent: buffer deltas and label lines

                // First, flush any partial content for this slot if we have complete lines
                if let Some(chunk) = out.append {
                    // Take ownership of current partial content, if any
                    let current = self.partial.remove(&slot);
                    let new_content = format!("{}{}", current.as_deref().unwrap_or(""), chunk);

                    // Check if the content contains newlines that complete lines
                    let parts: Vec<&str> = new_content.split('\n').collect();
                    if parts.len() > 1 {
                        // We have completed lines
                        let completed: Vec<String> = parts[..parts.len() - 1]
                            .iter()
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                            .collect();

                        for line_text in completed {
                            let labelled = Self::label_line(slot, &line_text);
                            self.push(OutLine {
                                kind: LineKind::Text,
                                origin: LineOrigin::Agent,
                                text: labelled,
                            });
                        }

                        // Keep the last incomplete part
                        let last_part = parts[parts.len() - 1].to_string();
                        if !last_part.is_empty() {
                            self.partial.insert(slot, last_part);
                        }
                    } else {
                        // No newlines, buffer it
                        self.partial.insert(slot, new_content);
                    }
                }

                // Process completed lines from out.lines
                for line in out.lines {
                    // Flush any partial content for this slot first
                    if let Some(partial_text) = self.partial.get(&slot) {
                        if !partial_text.is_empty() {
                            let labelled = Self::label_line(slot, partial_text);
                            self.push(OutLine {
                                kind: LineKind::Text,
                                origin: LineOrigin::Agent,
                                text: labelled,
                            });
                        }
                        self.partial.remove(&slot);
                    }

                    // For Agent-origin lines, label them; Orchestrator lines already name the agent
                    if line.origin == LineOrigin::Agent {
                        // Split on newlines and push each piece. Notice lines
                        // (a session's prompt, T12.1) keep their blank lines so
                        // the prompt's shape survives; every other kind skips
                        // them as before.
                        let keep_blank = line.kind == LineKind::Notice;
                        for piece in line.text.split('\n') {
                            if keep_blank || !piece.is_empty() {
                                let labelled = Self::label_line(slot, piece);
                                self.push(OutLine {
                                    kind: line.kind,
                                    origin: LineOrigin::Agent,
                                    text: labelled,
                                });
                            }
                        }
                    } else {
                        // Orchestrator-origin lines (started/finished) already have the agent name
                        self.push(line);
                    }
                }
            }
        }
    }

    /// Flushes all partial buffers, writing any incomplete lines as-is.
    /// Returns whether a line was pushed.
    pub fn flush_partial(&mut self) -> bool {
        let partial = std::mem::take(&mut self.partial);
        let pushed = !partial.is_empty();
        for (slot, text) in partial {
            self.push(OutLine {
                kind: LineKind::Text,
                origin: LineOrigin::Agent,
                text: Self::label_line(slot, &text),
            });
        }
        pushed
    }

    /// Labels a line with the slot identifier: `[1] `, `[2] `, or `[orchestrator] `.
    fn label_line(slot: AgentSlot, text: &str) -> String {
        let prefix = match slot {
            AgentSlot::Agent(n) => format!("[{n}] "),
            AgentSlot::Orchestrator => "[orchestrator] ".to_string(),
        };
        format!("{prefix}{text}")
    }
}

/// The output frame title's agent type: the active agent's name capitalised
/// ("planner" -> "Planner", "builder" -> "Builder"; T11.1).
pub fn agent_display(agent: &str) -> String {
    let mut chars = agent.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// A session's duration in human words (T42.1): `M sec` under a minute,
/// `N min M sec` under an hour (seconds zero-padded) and `N h M min` beyond
/// (minutes-within-the-hour zero-padded).
pub fn human_duration(duration: Duration) -> String {
    let total = duration.as_secs();
    let (mins, secs) = (total / 60, total % 60);
    if total < 60 {
        format!("{secs} sec")
    } else if total < 3600 {
        format!("{mins} min {secs:02} sec")
    } else {
        format!("{} h {:02} min", total / 3600, mins % 60)
    }
}

/// The started line appended to the output pane when one agent session begins
/// (T78.1): the agent type name exactly as the finished line shows it, the
/// provider it runs on, and the configured model when one exists.
pub fn started_line(agent: &str, provider: &str, model: Option<&str>) -> String {
    match model {
        Some(model) => format!("{} started ({provider}, {model})", agent_display(agent)),
        None => format!("{} started ({provider})", agent_display(agent)),
    }
}

/// The finished line appended to the output pane when one agent session ends
/// (T42.1): the agent type name exactly as the frame title shows it, the
/// outcome's word (`finished`, `failed` or `cancelled`) and the human duration.
pub fn finished_line(agent: &str, outcome: SessionOutcome, duration: Duration) -> String {
    let word = match outcome {
        SessionOutcome::Done | SessionOutcome::Finished => "finished",
        SessionOutcome::Failed => "failed",
        SessionOutcome::Cancelled => "cancelled",
    };
    format!(
        "{} {word} in {}",
        agent_display(agent),
        human_duration(duration)
    )
}

/// The started line for multi-agent execution: includes the slot identifier
/// when present (e.g., "Research 2 started (codex)").
pub fn started_line_with_slot(
    agent: &str,
    provider: &str,
    model: Option<&str>,
    slot: Option<AgentSlot>,
) -> String {
    let name = match slot {
        Some(AgentSlot::Agent(n)) => format!("{} {}", agent_display(agent), n),
        Some(AgentSlot::Orchestrator) => format!("{} orchestrator", agent_display(agent)),
        None => agent_display(agent),
    };
    match model {
        Some(model) => format!("{name} started ({provider}, {model})"),
        None => format!("{name} started ({provider})"),
    }
}

/// The finished line for multi-agent execution: includes the slot identifier
/// when present (e.g., "Research 2 finished in 5 sec").
pub fn finished_line_with_slot(
    agent: &str,
    outcome: SessionOutcome,
    duration: Duration,
    slot: Option<AgentSlot>,
) -> String {
    let name = match slot {
        Some(AgentSlot::Agent(n)) => format!("{} {}", agent_display(agent), n),
        Some(AgentSlot::Orchestrator) => format!("{} orchestrator", agent_display(agent)),
        None => agent_display(agent),
    };
    let word = match outcome {
        SessionOutcome::Done | SessionOutcome::Finished => "finished",
        SessionOutcome::Failed => "failed",
        SessionOutcome::Cancelled => "cancelled",
    };
    format!("{} {word} in {}", name, human_duration(duration))
}

/// What one engine event adds to the output pane.
#[derive(Debug, PartialEq, Eq)]
pub struct EventLines {
    /// The completed lines to push onto the pane, in order.
    pub lines: Vec<OutLine>,
    /// The streamed chunk an agent text delta merges into the pane's current
    /// line through [`Pane::append`]; `None` for every other event.
    pub append: Option<String>,
    /// The pane's open flag once this output is applied: a push closes the
    /// streaming line, an append keeps it open unless the chunk ends a
    /// line, and an event with no output leaves it alone.
    pub open: bool,
    /// The slot this output belongs to, if any. Used for per-agent tabs and
    /// labelled output in multi-agent execution.
    pub slot: Option<AgentSlot>,
}

impl EventLines {
    /// The output this event adds to an interactive shell's main stream
    /// (T29.1): always `slot: None`, so nothing is labelled or buffered per
    /// slot. A member agent's own output -- prompt, text, tool lines, streamed
    /// deltas -- stays off the main stream and lives only on its tab; of a
    /// member-slot event only the orchestrator-origin lines (the started and
    /// finished status lines) remain. The orchestrator's own slotted output
    /// and every slot-less event pass through unchanged, so the orchestrator
    /// behaves exactly like a single agent and its output carries no
    /// `[orchestrator]` prefix. `open` is the main pane's current open flag,
    /// which an event filtered down to nothing leaves untouched.
    pub fn for_main_stream(self, open: bool) -> Self {
        match self.slot {
            Some(AgentSlot::Agent(_)) => {
                let lines: Vec<OutLine> = self
                    .lines
                    .into_iter()
                    .filter(|line| line.origin == LineOrigin::Orchestrator)
                    .collect();
                EventLines {
                    open: if lines.is_empty() { open } else { false },
                    lines,
                    append: None,
                    slot: None,
                }
            }
            _ => EventLines { slot: None, ..self },
        }
    }
}

/// What one engine event adds to the output pane: the completed lines to
/// push, the streamed chunk to append and the pane's open flag once the
/// output is applied. Pure: the pane's contents are not needed, only its
/// open flag.
pub fn event_lines(event: &EngineEvent, open: bool) -> EventLines {
    match event {
        EngineEvent::TaskStarted { id, description } => line(
            LineOrigin::Orchestrator,
            LineKind::Heading,
            format!("── {id}: {description}"),
        ),
        EngineEvent::AgentStarted {
            agent,
            provider,
            model,
            prompt,
            slot,
        } => {
            let mut result = line(
                LineOrigin::Orchestrator,
                LineKind::Status,
                started_line_with_slot(agent, provider, model.as_deref(), *slot),
            );
            // T12.1: the full prompt follows the started line, one Notice line
            // per prompt line, blank lines kept and nothing truncated. The
            // lines carry the Agent origin so per-agent tabs and the slotted
            // pane label pick them up, and orchestrator.log (which keeps only
            // Orchestrator-origin lines) stays without them.
            for prompt_line in prompt.lines() {
                result.lines.push(OutLine {
                    kind: LineKind::Notice,
                    origin: LineOrigin::Agent,
                    text: prompt_line.to_string(),
                });
            }
            result.slot = *slot;
            result
        }
        EngineEvent::AgentFinished {
            agent,
            outcome,
            duration_ms,
            slot,
            ..
        } => {
            let mut result = line(
                LineOrigin::Orchestrator,
                LineKind::Status,
                finished_line_with_slot(
                    agent,
                    *outcome,
                    Duration::from_millis(*duration_ms),
                    *slot,
                ),
            );
            result.slot = *slot;
            result
        }
        EngineEvent::TaskFinished {
            id,
            outcome,
            commit,
        } => {
            let sha = commit
                .as_ref()
                .map(|c| format!(" ({c})"))
                .unwrap_or_default();
            let (kind, text) = match outcome {
                TaskOutcome::Done | TaskOutcome::Finished => {
                    (LineKind::Notice, format!("✔ {id} done{sha}"))
                }
                TaskOutcome::Failed => (LineKind::Error, format!("✘ {id} failed{sha}")),
                TaskOutcome::Cancelled => (LineKind::Notice, format!("■ {id} cancelled")),
            };
            line(LineOrigin::Orchestrator, kind, text)
        }
        EngineEvent::ConfigChanged {
            field,
            value,
            timing,
        } => {
            // The routing fields update the run state, not the pane.
            if matches!(field.as_str(), "builder_provider" | "builder_model") {
                no_lines(open)
            } else {
                let mut text = format!("Setting `{field}` changed to `{value}`");
                if *timing == ApplyTiming::NextUnitOfWork {
                    text.push_str(" (takes effect on the next start)");
                }
                line(LineOrigin::Orchestrator, LineKind::Notice, text)
            }
        }
        EngineEvent::Notice { level, text } => {
            let kind = if *level == NoticeLevel::Error {
                LineKind::Error
            } else {
                LineKind::Notice
            };
            line(LineOrigin::Orchestrator, kind, text.clone())
        }
        EngineEvent::Agent { event, slot } => {
            let mut result = agent_lines(event, open);
            result.slot = *slot;
            result
        }
        // T29.3 (SPEC section 7): once a multi-agent step's members are
        // announced, one status line tells the main stream how many
        // sub-agents the engine waits for. Orchestrator-origin and
        // slot-less, so it reaches the main stream, headless output and
        // `orchestrator.log`; the member tabs filter it out.
        EngineEvent::AwaitingMembers { count } => line(
            LineOrigin::Orchestrator,
            LineKind::Status,
            format!("Waiting for {count} sub-agents to finish…"),
        ),
        // The run-state events add no lines: phase, flags, the active agent,
        // the task list and the pipeline rail live in the caller's state.
        EngineEvent::PhaseChanged { .. }
        | EngineEvent::AgentChanged { .. }
        | EngineEvent::TasksChanged { .. }
        | EngineEvent::PlanningChanged { .. }
        | EngineEvent::DiscoveryChanged { .. }
        | EngineEvent::SoftStopChanged { .. }
        | EngineEvent::PipelineChanged { .. }
        | EngineEvent::ModelCatalogChanged { .. }
        | EngineEvent::OverridesChanged { .. }
        | EngineEvent::ProfilesChanged { .. }
        | EngineEvent::MemberFinished { .. } => no_lines(open),
    }
}

/// What one agent event adds to the output pane; agent lines carry
/// [`LineOrigin::Agent`].
fn agent_lines(event: &AgentEvent, open: bool) -> EventLines {
    match event {
        // A delta pushes no line: it merges into the pane's current line
        // through `Pane::append`, which owns the merge branch.
        AgentEvent::TextDelta { text } => EventLines {
            lines: vec![],
            append: Some(text.clone()),
            open: append_open(open, text),
            slot: None,
        },
        AgentEvent::Text { text } => line(LineOrigin::Agent, LineKind::Text, text.clone()),
        AgentEvent::Thinking { text } => line(LineOrigin::Agent, LineKind::Thinking, text.clone()),
        AgentEvent::ToolUse { name, input } => line(
            LineOrigin::Agent,
            LineKind::Tool,
            format!("▸ {name} {input}"),
        ),
        AgentEvent::ToolResult { output } => {
            line(LineOrigin::Agent, LineKind::Result, format!("  ↳ {output}"))
        }
        AgentEvent::Stderr { text } | AgentEvent::Error { text, .. } => {
            line(LineOrigin::Agent, LineKind::Error, text.clone())
        }
        AgentEvent::Result { text } => {
            if text.is_empty() {
                no_lines(open)
            } else {
                line(
                    LineOrigin::Agent,
                    LineKind::Result,
                    format!("result: {text}"),
                )
            }
        }
        // Usage feeds the run state's readout, not the pane.
        AgentEvent::Usage(_) => no_lines(open),
    }
}

/// One completed line from `origin`; a push closes the streaming line.
fn line(origin: LineOrigin, kind: LineKind, text: String) -> EventLines {
    EventLines {
        lines: vec![OutLine { kind, origin, text }],
        append: None,
        open: false,
        slot: None,
    }
}

/// No output: the pane's open flag passes through unchanged.
fn no_lines(open: bool) -> EventLines {
    EventLines {
        lines: vec![],
        append: None,
        open,
        slot: None,
    }
}

/// The pane's open flag after appending `chunk` (mirrors [`Pane::append`]):
/// an empty chunk changes nothing, a chunk that ends a line closes the
/// streaming line, any other chunk leaves it open.
fn append_open(open: bool, chunk: &str) -> bool {
    if chunk.is_empty() {
        open
    } else {
        !chunk.ends_with('\n')
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{ErrorKind, Phase, Usage};
    use crate::pipeline::PipelineState;
    use crate::settings::SettingValue;

    /// The expected output of an event that pushes exactly one line.
    fn one(kind: LineKind, origin: LineOrigin, text: &str) -> EventLines {
        EventLines {
            lines: vec![OutLine {
                kind,
                origin,
                text: text.into(),
            }],
            append: None,
            open: false,
            slot: None,
        }
    }

    #[test]
    fn human_duration_formats_seconds_minutes_and_hours() {
        assert_eq!(human_duration(Duration::from_secs(0)), "0 sec");
        assert_eq!(human_duration(Duration::from_secs(12)), "12 sec");
        assert_eq!(human_duration(Duration::from_secs(59)), "59 sec");
        assert_eq!(human_duration(Duration::from_secs(125)), "2 min 05 sec");
        assert_eq!(human_duration(Duration::from_secs(825)), "13 min 45 sec");
        assert_eq!(human_duration(Duration::from_secs(3600)), "1 h 00 min");
        assert_eq!(human_duration(Duration::from_secs(3900)), "1 h 05 min");
    }

    #[test]
    fn started_line_names_the_agent_provider_and_model() {
        assert_eq!(
            started_line("builder", "mock", Some("m-brand")),
            "Builder started (mock, m-brand)"
        );
        // No configured model: the model part is omitted cleanly (T78.1).
        assert_eq!(
            started_line("builder", "mock", None),
            "Builder started (mock)"
        );
        assert_eq!(
            started_line("planner", "vibe", Some("mistral-large")),
            "Planner started (vibe, mistral-large)"
        );
        assert_eq!(
            started_line("discovery", "claude", None),
            "Discovery started (claude)"
        );
    }

    #[test]
    fn finished_line_names_the_agent_and_the_outcome() {
        assert_eq!(
            finished_line(
                "builder",
                SessionOutcome::Finished,
                Duration::from_secs(125)
            ),
            "Builder finished in 2 min 05 sec"
        );
        assert_eq!(
            finished_line(
                "planner",
                SessionOutcome::Finished,
                Duration::from_secs(825)
            ),
            "Planner finished in 13 min 45 sec"
        );
        assert_eq!(
            finished_line("builder", SessionOutcome::Failed, Duration::from_secs(12)),
            "Builder failed in 12 sec"
        );
        assert_eq!(
            finished_line(
                "discovery",
                SessionOutcome::Cancelled,
                Duration::from_secs(45)
            ),
            "Discovery cancelled in 45 sec"
        );
    }

    #[test]
    fn push_closes_the_streaming_line() {
        let mut pane = Pane::default();
        pane.append(LineOrigin::Agent, "abc");
        assert!(pane.is_open());
        pane.push(OutLine {
            kind: LineKind::Notice,
            origin: LineOrigin::Orchestrator,
            text: "done".into(),
        });
        assert!(!pane.is_open());
        assert_eq!(pane.lines.len(), 2);
    }

    #[test]
    fn append_merges_into_the_open_line_and_starts_a_new_text_line_when_closed() {
        let mut pane = Pane::default();
        pane.append(LineOrigin::Agent, "Hel");
        pane.append(LineOrigin::Agent, "lo");
        assert_eq!(pane.lines.len(), 1);
        assert_eq!(pane.lines[0].kind, LineKind::Text);
        assert_eq!(pane.lines[0].origin, LineOrigin::Agent);
        assert_eq!(pane.lines[0].text, "Hello");

        // Once a push closed the streaming line, an append starts a new Text
        // line of the given origin instead of merging.
        pane.push(OutLine {
            kind: LineKind::Notice,
            origin: LineOrigin::Orchestrator,
            text: "done".into(),
        });
        pane.append(LineOrigin::Agent, "next");
        assert_eq!(pane.lines.len(), 3);
        assert_eq!(pane.lines[2].kind, LineKind::Text);
        assert_eq!(pane.lines[2].origin, LineOrigin::Agent);
        assert_eq!(pane.lines[2].text, "next");
    }

    #[test]
    fn append_splits_on_newlines_and_skips_empty_pieces() {
        let mut pane = Pane::default();
        pane.append(LineOrigin::Agent, "a\n\nb\n");
        let texts: Vec<&str> = pane.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["a", "b"]);
        // The chunk ended a line, so the streaming line is closed.
        assert!(!pane.is_open());
    }

    #[test]
    fn an_empty_append_leaves_the_pane_alone() {
        let mut pane = Pane::default();
        pane.append(LineOrigin::Agent, "abc");
        assert!(pane.is_open());
        pane.append(LineOrigin::Agent, "");
        assert!(pane.is_open());
        assert_eq!(pane.lines.len(), 1);

        let mut pane = Pane::default();
        pane.append(LineOrigin::Agent, "");
        assert!(!pane.is_open());
        assert!(pane.is_empty());
    }

    #[test]
    fn the_pane_keeps_at_most_its_limit_lines() {
        let mut pane = Pane::default();
        for i in 0..=DEFAULT_OUTPUT_LIMIT {
            pane.push(OutLine {
                kind: LineKind::Text,
                origin: LineOrigin::Agent,
                text: i.to_string(),
            });
        }
        assert_eq!(pane.lines.len(), DEFAULT_OUTPUT_LIMIT);
        // The oldest line scrolled off for good.
        assert_eq!(pane.lines[0].text, "1");
        assert_eq!(
            pane.lines[DEFAULT_OUTPUT_LIMIT - 1].text,
            DEFAULT_OUTPUT_LIMIT.to_string()
        );
        assert_eq!(pane.evicted(), 1);
    }

    /// T31.1: a pane built with a small limit keeps the newest lines and
    /// counts every line evicted from the front.
    #[test]
    fn with_limit_keeps_the_newest_lines_and_counts_the_evicted() {
        let mut pane = Pane::with_limit(3);
        assert_eq!(pane.limit(), 3);
        for i in 0..6 {
            pane.push(OutLine {
                kind: LineKind::Text,
                origin: LineOrigin::Agent,
                text: i.to_string(),
            });
        }
        let texts: Vec<&str> = pane.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["3", "4", "5"]);
        assert_eq!(pane.evicted(), 3);
        // The limit clamps to at least one line.
        let mut pane = Pane::with_limit(0);
        assert_eq!(pane.limit(), 1);
        pane.push(OutLine {
            kind: LineKind::Text,
            origin: LineOrigin::Agent,
            text: "only".into(),
        });
        pane.push(OutLine {
            kind: LineKind::Text,
            origin: LineOrigin::Agent,
            text: "one".into(),
        });
        assert_eq!(pane.lines.len(), 1);
        assert_eq!(pane.lines[0].text, "one");
        assert_eq!(pane.evicted(), 1);
    }

    /// T31.1: lowering the limit trims the oldest lines at once and counts
    /// them as evicted; raising it keeps every line the pane holds.
    #[test]
    fn set_limit_trims_at_once_when_lowering_and_keeps_lines_when_raising() {
        let mut pane = Pane::with_limit(5);
        for i in 0..5 {
            pane.push(OutLine {
                kind: LineKind::Text,
                origin: LineOrigin::Agent,
                text: i.to_string(),
            });
        }
        pane.set_limit(2);
        assert_eq!(pane.limit(), 2);
        let texts: Vec<&str> = pane.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["3", "4"]);
        assert_eq!(pane.evicted(), 3);
        // Raising keeps the lines; the next pushes evict only past the new limit.
        pane.set_limit(4);
        assert_eq!(pane.lines.len(), 2);
        assert_eq!(pane.evicted(), 3);
        for i in 5..7 {
            pane.push(OutLine {
                kind: LineKind::Text,
                origin: LineOrigin::Agent,
                text: i.to_string(),
            });
        }
        let texts: Vec<&str> = pane.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts, ["3", "4", "5", "6"]);
        assert_eq!(pane.evicted(), 3);
        // The limit clamps to at least one line.
        pane.set_limit(0);
        assert_eq!(pane.limit(), 1);
        assert_eq!(pane.lines.len(), 1);
        assert_eq!(pane.lines[0].text, "6");
    }

    #[test]
    fn task_started_makes_an_orchestrator_heading_that_closes_the_streaming_line() {
        let event = EngineEvent::TaskStarted {
            id: "T1.2".into(),
            description: "add the parser".into(),
        };
        assert_eq!(
            event_lines(&event, true),
            one(
                LineKind::Heading,
                LineOrigin::Orchestrator,
                "── T1.2: add the parser"
            )
        );
    }

    #[test]
    fn agent_started_and_finished_make_orchestrator_status_lines() {
        let started = EngineEvent::AgentStarted {
            agent: "builder".into(),
            provider: "mock".into(),
            model: Some("m-brand".into()),
            prompt: String::new(),
            slot: None,
        };
        assert_eq!(
            event_lines(&started, false),
            one(
                LineKind::Status,
                LineOrigin::Orchestrator,
                "Builder started (mock, m-brand)"
            )
        );
        let finished = EngineEvent::AgentFinished {
            agent: "builder".into(),
            outcome: SessionOutcome::Finished,
            duration_ms: 125_000,
            slot: None,
        };
        assert_eq!(
            event_lines(&finished, false),
            one(
                LineKind::Status,
                LineOrigin::Orchestrator,
                "Builder finished in 2 min 05 sec"
            )
        );
    }

    #[test]
    fn task_finished_makes_orchestrator_notice_and_error_lines() {
        let done = EngineEvent::TaskFinished {
            id: "T1.2".into(),
            outcome: TaskOutcome::Done,
            commit: Some("abc1234".into()),
        };
        assert_eq!(
            event_lines(&done, false),
            one(
                LineKind::Notice,
                LineOrigin::Orchestrator,
                "✔ T1.2 done (abc1234)"
            )
        );
        let failed = EngineEvent::TaskFinished {
            id: "T1.2".into(),
            outcome: TaskOutcome::Failed,
            commit: None,
        };
        assert_eq!(
            event_lines(&failed, false),
            one(LineKind::Error, LineOrigin::Orchestrator, "✘ T1.2 failed")
        );
        let cancelled = EngineEvent::TaskFinished {
            id: "T1.2".into(),
            outcome: TaskOutcome::Cancelled,
            commit: None,
        };
        assert_eq!(
            event_lines(&cancelled, false),
            one(
                LineKind::Notice,
                LineOrigin::Orchestrator,
                "■ T1.2 cancelled"
            )
        );
    }

    #[test]
    fn config_changed_routes_builder_provider_and_model_away_from_the_pane() {
        for field in ["builder_provider", "builder_model"] {
            let event = EngineEvent::ConfigChanged {
                field: field.into(),
                value: SettingValue::Str("mock".into()),
                timing: ApplyTiming::Immediate,
            };
            assert_eq!(event_lines(&event, true), no_lines(true), "{event:?}");
        }
    }

    #[test]
    fn config_changed_makes_an_orchestrator_notice_with_its_apply_timing() {
        let immediate = EngineEvent::ConfigChanged {
            field: "agent_timeout_secs".into(),
            value: SettingValue::Uint(120),
            timing: ApplyTiming::Immediate,
        };
        assert_eq!(
            event_lines(&immediate, false),
            one(
                LineKind::Notice,
                LineOrigin::Orchestrator,
                "Setting `agent_timeout_secs` changed to `120`"
            )
        );
        let next = EngineEvent::ConfigChanged {
            field: "agent_timeout_secs".into(),
            value: SettingValue::Uint(120),
            timing: ApplyTiming::NextUnitOfWork,
        };
        assert_eq!(
            event_lines(&next, false),
            one(
                LineKind::Notice,
                LineOrigin::Orchestrator,
                "Setting `agent_timeout_secs` changed to `120` (takes effect on the next start)"
            )
        );
    }

    /// `LineKind::Error` is produced by both an orchestrator notice and an
    /// agent's stderr/error events; the origin separates them (T183.1).
    #[test]
    fn error_lines_record_whether_they_came_from_the_orchestrator_or_an_agent() {
        let notice = EngineEvent::Notice {
            level: NoticeLevel::Error,
            text: "engine blew up".into(),
        };
        assert_eq!(
            event_lines(&notice, false),
            one(LineKind::Error, LineOrigin::Orchestrator, "engine blew up")
        );
        let info = EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: "hello".into(),
        };
        assert_eq!(
            event_lines(&info, false),
            one(LineKind::Notice, LineOrigin::Orchestrator, "hello")
        );
        let stderr = EngineEvent::Agent {
            event: AgentEvent::Stderr {
                text: "agent blew up".into(),
            },
            slot: None,
        };
        assert_eq!(
            event_lines(&stderr, false),
            one(LineKind::Error, LineOrigin::Agent, "agent blew up")
        );
        let error = EngineEvent::Agent {
            event: AgentEvent::Error {
                kind: ErrorKind::ModelNotLoaded { model: None },
                text: "no model".into(),
            },
            slot: None,
        };
        assert_eq!(
            event_lines(&error, false),
            one(LineKind::Error, LineOrigin::Agent, "no model")
        );
    }

    #[test]
    fn the_run_state_events_add_no_lines_and_leave_the_open_flag_alone() {
        let events = [
            EngineEvent::PhaseChanged {
                phase: Phase::Running,
            },
            EngineEvent::AgentChanged {
                agent: "builder".into(),
                started_ms: 0,
            },
            EngineEvent::TasksChanged { tasks: vec![] },
            EngineEvent::PlanningChanged { planning: true },
            EngineEvent::DiscoveryChanged { discovering: true },
            EngineEvent::SoftStopChanged { pending: true },
            EngineEvent::PipelineChanged {
                state: PipelineState::today(),
            },
            EngineEvent::ModelCatalogChanged {
                catalog: crate::event::ProviderCatalog::default(),
            },
        ];
        for event in &events {
            assert_eq!(event_lines(event, true), no_lines(true), "{event:?}");
            assert_eq!(event_lines(event, false), no_lines(false), "{event:?}");
        }
    }

    #[test]
    fn agent_events_make_agent_lines() {
        let cases: [(AgentEvent, LineKind, &str); 5] = [
            (AgentEvent::Text { text: "hi".into() }, LineKind::Text, "hi"),
            (
                AgentEvent::Thinking { text: "hmm".into() },
                LineKind::Thinking,
                "hmm",
            ),
            (
                AgentEvent::ToolUse {
                    name: "Bash".into(),
                    input: "ls".into(),
                },
                LineKind::Tool,
                "▸ Bash ls",
            ),
            (
                AgentEvent::ToolResult {
                    output: "done".into(),
                },
                LineKind::Result,
                "  ↳ done",
            ),
            (
                AgentEvent::Result {
                    text: "the answer".into(),
                },
                LineKind::Result,
                "result: the answer",
            ),
        ];
        for (event, kind, text) in cases {
            let event = EngineEvent::Agent { event, slot: None };
            assert_eq!(
                event_lines(&event, false),
                one(kind, LineOrigin::Agent, text),
                "{event:?}"
            );
        }
    }

    #[test]
    fn an_empty_agent_result_and_usage_add_no_lines() {
        let empty = EngineEvent::Agent {
            event: AgentEvent::Result {
                text: String::new(),
            },
            slot: None,
        };
        assert_eq!(event_lines(&empty, true), no_lines(true));
        let usage = EngineEvent::Agent {
            event: AgentEvent::Usage(Usage::default()),
            slot: None,
        };
        assert_eq!(event_lines(&usage, false), no_lines(false));
    }

    #[test]
    fn a_text_delta_appends_and_tracks_the_open_flag() {
        let delta = |text: &str| EngineEvent::Agent {
            event: AgentEvent::TextDelta { text: text.into() },
            slot: None,
        };
        // A chunk that does not end a line leaves the streaming line open.
        let out = event_lines(&delta("abc"), true);
        assert_eq!(out.append.as_deref(), Some("abc"));
        assert!(out.lines.is_empty());
        assert!(out.open);
        // A chunk that ends a line closes it.
        assert!(!event_lines(&delta("abc\n"), true).open);
        // An empty chunk changes nothing, open flag included.
        let out = event_lines(&delta(""), true);
        assert_eq!(out.append.as_deref(), Some(""));
        assert!(out.open);
        assert!(!event_lines(&delta(""), false).open);
        // Appending to a closed pane opens the streaming line again.
        let out = event_lines(&delta("abc"), false);
        assert_eq!(out.append.as_deref(), Some("abc"));
        assert!(out.open);
    }

    /// The safety net for the TUI rewiring (T183.2): feeding a run's events
    /// through `event_lines` into a real `Pane` produces exactly the lines
    /// the shell's reducer shows.
    #[test]
    fn a_run_through_event_lines_into_a_pane_shows_the_same_lines() {
        let mut pane = Pane::default();
        let events = [
            EngineEvent::TaskStarted {
                id: "T1.2".into(),
                description: "add the parser".into(),
            },
            EngineEvent::AgentStarted {
                agent: "builder".into(),
                provider: "mock".into(),
                model: None,
                prompt: String::new(),
                slot: None,
            },
            EngineEvent::Agent {
                event: AgentEvent::TextDelta { text: "Hel".into() },
                slot: None,
            },
            EngineEvent::Agent {
                event: AgentEvent::TextDelta { text: "lo".into() },
                slot: None,
            },
            EngineEvent::Agent {
                event: AgentEvent::Text {
                    text: "working on it".into(),
                },
                slot: None,
            },
            EngineEvent::AgentFinished {
                agent: "builder".into(),
                outcome: SessionOutcome::Finished,
                duration_ms: 125_000,
                slot: None,
            },
            EngineEvent::TaskFinished {
                id: "T1.2".into(),
                outcome: TaskOutcome::Done,
                commit: None,
            },
        ];
        for event in &events {
            let out = event_lines(event, pane.is_open());
            for line in out.lines {
                pane.push(line);
            }
            if let Some(chunk) = out.append {
                pane.append(LineOrigin::Agent, &chunk);
            }
            assert_eq!(pane.is_open(), out.open, "{event:?}");
        }
        let actual: Vec<(LineKind, LineOrigin, String)> = pane
            .lines
            .iter()
            .map(|line| (line.kind, line.origin, line.text.clone()))
            .collect();
        assert_eq!(
            actual,
            [
                (
                    LineKind::Heading,
                    LineOrigin::Orchestrator,
                    "── T1.2: add the parser".to_string()
                ),
                (
                    LineKind::Status,
                    LineOrigin::Orchestrator,
                    "Builder started (mock)".to_string()
                ),
                (LineKind::Text, LineOrigin::Agent, "Hello".to_string()),
                (
                    LineKind::Text,
                    LineOrigin::Agent,
                    "working on it".to_string()
                ),
                (
                    LineKind::Status,
                    LineOrigin::Orchestrator,
                    "Builder finished in 2 min 05 sec".to_string()
                ),
                (
                    LineKind::Notice,
                    LineOrigin::Orchestrator,
                    "✔ T1.2 done".to_string()
                ),
            ]
        );
    }

    /// T12.1: an AgentStarted with a multi-line prompt yields the Status line
    /// first, then exactly one Notice/Agent line per prompt line -- blank
    /// lines kept, indentation kept, nothing truncated -- with the event's slot.
    #[test]
    fn agent_started_prompt_maps_to_notice_agent_lines_after_the_status_line() {
        let long_line = "x".repeat(500);
        let prompt = format!("line one\n\n  indented\n{long_line}\nlast");
        let event = EngineEvent::AgentStarted {
            agent: "builder".into(),
            provider: "mock".into(),
            model: None,
            prompt: prompt.clone(),
            slot: Some(AgentSlot::Agent(2)),
        };
        let out = event_lines(&event, false);
        // The Status line comes first.
        assert_eq!(out.lines[0].kind, LineKind::Status);
        assert_eq!(out.lines[0].origin, LineOrigin::Orchestrator);
        assert_eq!(out.lines[0].text, "Builder 2 started (mock)");
        // Then one Notice/Agent line per prompt line, in order, untruncated.
        let prompt_lines: Vec<&str> = prompt.lines().collect();
        assert_eq!(out.lines.len(), 1 + prompt_lines.len());
        for (i, expected) in prompt_lines.iter().enumerate() {
            let line = &out.lines[i + 1];
            assert_eq!(line.kind, LineKind::Notice, "line {i}");
            assert_eq!(line.origin, LineOrigin::Agent, "line {i}");
            assert_eq!(line.text, *expected, "line {i}");
        }
        // The slot travels with the output.
        assert_eq!(out.slot, Some(AgentSlot::Agent(2)));
    }

    /// T12.1: an empty prompt yields only the started line.
    #[test]
    fn agent_started_with_an_empty_prompt_yields_only_the_status_line() {
        let event = EngineEvent::AgentStarted {
            agent: "builder".into(),
            provider: "mock".into(),
            model: None,
            prompt: String::new(),
            slot: None,
        };
        let out = event_lines(&event, false);
        assert_eq!(out.lines.len(), 1);
        assert_eq!(out.lines[0].kind, LineKind::Status);
    }

    /// T29.1: the main-stream filter keeps a member's started and finished
    /// status lines but drops its prompt, text and tool output, and always
    /// clears the slot so nothing is labelled.
    #[test]
    fn for_main_stream_keeps_only_the_orchestrator_origin_lines_of_a_member() {
        // A member's start: the status line stays, the prompt lines go.
        let started = EngineEvent::AgentStarted {
            agent: "research".into(),
            provider: "mock".into(),
            model: None,
            prompt: "alpha\nbeta".into(),
            slot: Some(AgentSlot::Agent(2)),
        };
        let out = event_lines(&started, false).for_main_stream(false);
        assert_eq!(out.slot, None);
        assert_eq!(out.append, None);
        assert!(!out.open);
        assert_eq!(
            out.lines,
            vec![OutLine {
                kind: LineKind::Status,
                origin: LineOrigin::Orchestrator,
                text: "Research 2 started (mock)".into(),
            }]
        );

        // A member's finish: the status line stays.
        let finished = EngineEvent::AgentFinished {
            agent: "research".into(),
            outcome: SessionOutcome::Finished,
            duration_ms: 5_000,
            slot: Some(AgentSlot::Agent(2)),
        };
        let out = event_lines(&finished, false).for_main_stream(false);
        assert_eq!(out.slot, None);
        assert_eq!(out.lines.len(), 1);
        assert_eq!(out.lines[0].text, "Research 2 finished in 5 sec");

        // A member's own output: text, tool lines and deltas all drop out,
        // and the pane's open flag passes through untouched.
        for event in [
            EngineEvent::Agent {
                event: AgentEvent::Text { text: "hi".into() },
                slot: Some(AgentSlot::Agent(2)),
            },
            EngineEvent::Agent {
                event: AgentEvent::ToolUse {
                    name: "Bash".into(),
                    input: "ls".into(),
                },
                slot: Some(AgentSlot::Agent(2)),
            },
            EngineEvent::Agent {
                event: AgentEvent::TextDelta {
                    text: "chunk".into(),
                },
                slot: Some(AgentSlot::Agent(2)),
            },
        ] {
            let out = event_lines(&event, true).for_main_stream(true);
            assert_eq!(out.slot, None, "{event:?}");
            assert!(out.lines.is_empty(), "{event:?}");
            assert_eq!(out.append, None, "{event:?}");
            assert!(out.open, "{event:?}");
            let out = event_lines(&event, false).for_main_stream(false);
            assert!(!out.open, "{event:?}");
        }
    }

    /// T29.1: the orchestrator's own slotted output and slot-less events pass
    /// through the main-stream filter unchanged but for the slot, so the
    /// orchestrator behaves exactly like a single agent, unlabelled.
    #[test]
    fn for_main_stream_passes_the_orchestrator_and_slot_less_events_through() {
        // An orchestrator delta keeps its append and its open flag.
        let delta = EngineEvent::Agent {
            event: AgentEvent::TextDelta { text: "abc".into() },
            slot: Some(AgentSlot::Orchestrator),
        };
        let out = event_lines(&delta, false).for_main_stream(false);
        assert_eq!(out.slot, None);
        assert_eq!(out.append.as_deref(), Some("abc"));
        assert!(out.open);

        // An orchestrator text line keeps its line, unlabelled.
        let text = EngineEvent::Agent {
            event: AgentEvent::Text { text: "hi".into() },
            slot: Some(AgentSlot::Orchestrator),
        };
        let out = event_lines(&text, false).for_main_stream(false);
        assert_eq!(out.slot, None);
        assert_eq!(
            out.lines,
            vec![OutLine {
                kind: LineKind::Text,
                origin: LineOrigin::Agent,
                text: "hi".into(),
            }]
        );

        // A slot-less event is untouched.
        let notice = EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: "hello".into(),
        };
        assert_eq!(
            event_lines(&notice, true).for_main_stream(true),
            event_lines(&notice, true)
        );

        // Applying the filtered output to a pane leaves no label behind.
        let mut pane = Pane::default();
        let started = EngineEvent::AgentStarted {
            agent: "research".into(),
            provider: "mock".into(),
            model: None,
            prompt: String::new(),
            slot: Some(AgentSlot::Orchestrator),
        };
        let open = pane.is_open();
        pane.apply(event_lines(&started, open).for_main_stream(open));
        let delta = EngineEvent::Agent {
            event: AgentEvent::TextDelta {
                text: "working".into(),
            },
            slot: Some(AgentSlot::Orchestrator),
        };
        let open = pane.is_open();
        pane.apply(event_lines(&delta, open).for_main_stream(open));
        let texts: Vec<&str> = pane.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Research orchestrator started (mock)", "working"]);
    }

    /// T29.1: `MemberFinished` adds no lines anywhere.
    #[test]
    fn member_finished_adds_no_lines() {
        let event = EngineEvent::MemberFinished {
            member: 1,
            outcome: SessionOutcome::Failed,
        };
        assert_eq!(event_lines(&event, true), no_lines(true));
        assert_eq!(event_lines(&event, false), no_lines(false));
    }

    /// T29.3: `AwaitingMembers` maps to one Orchestrator-origin, slot-less
    /// status line, so the main stream, headless output and
    /// `orchestrator.log` show it and the member tabs can filter it out.
    #[test]
    fn awaiting_members_makes_one_orchestrator_status_line() {
        let event = EngineEvent::AwaitingMembers { count: 3 };
        let out = event_lines(&event, true);
        assert_eq!(
            out,
            one(
                LineKind::Status,
                LineOrigin::Orchestrator,
                "Waiting for 3 sub-agents to finish…"
            )
        );
        assert_eq!(out.slot, None);
        // The main-stream filter keeps the slot-less line unchanged.
        assert_eq!(
            event_lines(&event, false).for_main_stream(false),
            event_lines(&event, false)
        );
    }

    /// T12.1: a Pane fed two slotted AgentStarted events keeps each prompt
    /// directly after its own started line, labelled `[1] ` / `[2] `, with
    /// blank prompt lines kept.
    #[test]
    fn slotted_pane_keeps_each_prompt_after_its_own_started_line() {
        let mut pane = Pane::default();
        for (n, prompt) in [(1u32, "alpha\n\nbeta"), (2u32, "gamma")] {
            let event = EngineEvent::AgentStarted {
                agent: "research".into(),
                provider: "mock".into(),
                model: None,
                prompt: prompt.to_string(),
                slot: Some(AgentSlot::Agent(n)),
            };
            let out = event_lines(&event, pane.is_open());
            pane.apply(out);
        }
        let texts: Vec<&str> = pane.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Research 1 started (mock)",
                "[1] alpha",
                "[1] ", // blank prompt line kept
                "[1] beta",
                "Research 2 started (mock)",
                "[2] gamma",
            ]
        );
        // The prompt lines carry the Notice kind and Agent origin.
        for line in pane.lines.iter().skip(1) {
            if line.text.starts_with("[1]") || line.text.starts_with("[2]") {
                assert_eq!(line.kind, LineKind::Notice);
                assert_eq!(line.origin, LineOrigin::Agent);
            }
        }
    }
}
