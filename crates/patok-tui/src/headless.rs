//! The headless driver: the agent output frame's content, line by line on a writer,
//! with the build run to completion. Renders nothing; `App` is reused as the line
//! builder so the streamed lines are exactly the ones the frame displays.

use std::io::Write;

use crossterm::style::Stylize;
use patok_core::event::{EngineEvent, Phase, TaskOutcome};
use patok_core::output::{LineKind, OutLine};
use patok_core::rejection::{BUILD_ALREADY_RUNNING, NO_PENDING_TASKS, NO_TASK_FILE};
use patok_proto::engine_client::EngineClient;
use patok_proto::{StartBuild, command_request};
use tokio_util::sync::CancellationToken;
use tonic::transport::Channel;

use crate::app::App;
use crate::driver::Update;
use crate::theme::Theme;

/// How the headless run ended.
#[derive(Debug, PartialEq, Eq)]
pub enum HeadlessOutcome {
    /// Every task in the store is done.
    Completed,
    /// The build failed or an engine error stopped it; the message is for the operator.
    Failed(String),
    /// Interrupted (SIGINT/SIGTERM); the engine still needs stopping by the caller.
    Interrupted,
    /// A build is already running on the engine, so the requested profile
    /// cannot be applied; the running build and the engine are left alone
    /// (the caller must not stop them). The message is for the operator.
    Busy(String),
    /// The engine refused the run (an unknown profile name, an engine too
    /// old to know the profile field, ...); the message is for the operator.
    Refused(String),
}

/// Attaches, starts the build in sprint mode and streams the
/// agent output frame's content -- agent messages, task lines and agent lifecycle
/// status lines -- to `out` line by line as it arrives. Ends once every task in the
/// store is done, the build fails, an engine error stops it, or `interrupt` is
/// cancelled. Sprint mode applies to the started build session only and nothing is
/// saved; a build already running at attach keeps its own mode. With `color`,
/// the streamed lines wear the user's theme colours — the same kind-to-colour
/// mapping the frame renders with; without it the output stays plain.
///
/// With `profile`, that one session runs on the named profile instead of the
/// configured one (`default` means no profile): the engine builds the
/// session's settings from a fresh config merge with the profile selected,
/// writes nothing, and the profile stays in force for every task and role.
/// An unknown name is refused before any task starts; a build already running
/// when this run attaches ends the run as [`HeadlessOutcome::Busy`] instead of
/// being followed, and the engine is left running.
pub async fn run_until<W: Write>(
    mut client: EngineClient<Channel>,
    out: &mut W,
    interrupt: CancellationToken,
    color: bool,
    profile: Option<String>,
) -> anyhow::Result<HeadlessOutcome> {
    // The same attach path the shell takes, so the snapshot decode and the recent-event
    // replay are identical: a headless run attaching mid-build shows the prior output
    // first, like the frame does.
    let (mut app, mut updates) =
        crate::run::attach(&mut client, crate::app::MainStream::Labelled).await?;
    let mut printer = Printer {
        theme: color.then(|| app.theme()),
        ..Printer::default()
    };
    printer.drain(out, &app)?;

    // An engine older than the profile field would silently ignore it, so
    // the run must not start on one. A build already running wins over this
    // guard: it is left alone either way (the advance below reports Busy).
    if let Some(name) = profile.as_deref()
        && app.version_mismatch
        && app.run.phase != Phase::Running
    {
        let engine_version = app.engine_version.clone();
        return Ok(exit(
            out,
            &mut app,
            &mut printer,
            HeadlessOutcome::Refused(format!(
                "cannot apply profile \"{name}\": the running engine ({engine_version}) does not support --profile; stop it with `patok daemon stop` and run headless again"
            )),
        ));
    }

    // Locally recorded completions: the store's TasksChanged can lag the final
    // PhaseChanged, so the last task's Done is recorded here too.
    let mut done: Vec<String> = Vec::new();
    let mut failed: Option<String> = None;
    let mut build_requested = false;
    // The engine flips its phase synchronously when a build is accepted, but the
    // PhaseChanged event arrives on the stream afterwards -- until it does, the
    // snapshot still says idle and a requested build must not read as stopped.
    let mut build_started = false;
    let mut stopped_reason: Option<String> = None;

    // The attach state decides the first move: follow a running build, complete a
    // finished store, or start the build on a pending one.
    if let Some(outcome) = advance(
        &mut client,
        &app,
        &done,
        &mut failed,
        &mut build_requested,
        build_started,
        &profile,
    )
    .await
    {
        return Ok(exit(out, &mut app, &mut printer, outcome));
    }

    loop {
        tokio::select! {
            _ = interrupt.cancelled() => {
                return Ok(exit(out, &mut app, &mut printer, HeadlessOutcome::Interrupted));
            }
            update = crate::driver::next_update(&mut updates) => match update {
                Update::Event(event) => {
                    match &event {
                        EngineEvent::PhaseChanged { phase: Phase::Running } => {
                            build_started = true
                        }
                        EngineEvent::TaskFinished {
                            id,
                            outcome: TaskOutcome::Done,
                            ..
                        } => done.push(id.clone()),
                        EngineEvent::TaskFinished {
                            id,
                            outcome: TaskOutcome::Failed,
                            ..
                        } => {
                            failed = Some(format!("task {id} failed; the build stopped"))
                        }
                        _ => {}
                    }
                    app.apply(event);
                    printer.drain(out, &app)?;
                    if let Some(outcome) = advance(
                        &mut client,
                        &app,
                        &done,
                        &mut failed,
                        &mut build_requested,
                        build_started,
                        &profile,
                    )
                    .await
                    {
                        return Ok(exit(out, &mut app, &mut printer, outcome));
                    }
                }
                // The frame would show a status note; without one the run
                // keeps going on the events that do decode.
                Update::UnreadableEvent { kind, error } => {
                    eprintln!("headless: unreadable {kind} event: {error}")
                }
                Update::ShutdownNotice(reason) => {
                    printer.note(out, format!("Engine stopping: {reason}"))?;
                    stopped_reason = Some(reason);
                }
                Update::Ignored => {}
                Update::StreamEnded => {
                    let outcome = if all_done(&app, &done) {
                        HeadlessOutcome::Completed
                    } else {
                        HeadlessOutcome::Failed(stopped_reason.unwrap_or_else(|| {
                            "the engine stopped before the build completed".into()
                        }))
                    };
                    return Ok(exit(out, &mut app, &mut printer, outcome));
                }
                Update::ConnectionLost(message) => {
                    // Flush partial buffers before exit
                    if app.run.output.flush_partial() {
                        printer.drain(out, &app)?;
                    }
                    printer.finish(out)?;
                    return Ok(HeadlessOutcome::Failed(format!(
                        "lost the engine connection: {message}"
                    )));
                }
            },
        }
    }
}

/// The idle-state decision: complete when every task is done, fail when the build
/// failed or already stopped with work pending, and start the build on a pending
/// store -- once. A build already running at attach never passes through here until
/// it ends, so headless follows it instead of starting a second one; with a
/// `profile` it must not be followed at all -- the profile cannot be applied to it,
/// so the run ends as [`HeadlessOutcome::Busy`] and the build is left running.
/// `build_started` marks that the requested build's PhaseChanged has arrived; before
/// it does, an idle-looking snapshot is the race above, not a stopped build.
///
/// With a `profile`, the StartBuild goes out even when the store is already all
/// done: the engine validates the profile name before it looks for a pending
/// task, so an unknown name is still refused. A valid name reads as
/// [`HeadlessOutcome::Completed`] when there is no task file, or when there is
/// nothing pending and every entry is done; an unfinished entry such as a
/// malformed line reads as [`HeadlessOutcome::Failed`].
async fn advance(
    client: &mut EngineClient<Channel>,
    app: &App,
    done: &[String],
    failed: &mut Option<String>,
    build_requested: &mut bool,
    build_started: bool,
    profile: &Option<String>,
) -> Option<HeadlessOutcome> {
    // A profile cannot be applied to a build that is already running: not
    // the one attached to, and not one another client starts while this run
    // waits. The build and the engine are left alone.
    if let Some(name) = profile.as_deref()
        && !*build_requested
        && app.run.phase == Phase::Running
    {
        return Some(HeadlessOutcome::Busy(format!(
            "cannot apply profile \"{name}\": a build is already running on the engine; it is left running"
        )));
    }
    if !app.is_idle() {
        return None;
    }
    // With a profile and no build requested yet, an all-done store still
    // submits StartBuild below, so the engine validates the profile name.
    if all_done(app, done) && (profile.is_none() || *build_requested) {
        return Some(HeadlessOutcome::Completed);
    }
    if let Some(error) = failed.take() {
        return Some(HeadlessOutcome::Failed(error));
    }
    if *build_requested {
        if !build_started {
            return None;
        }
        let pending = app.run.tasks.iter().filter(|t| !t.done).count();
        return Some(HeadlessOutcome::Failed(format!(
            "the build stopped with {pending} task(s) pending"
        )));
    }
    match crate::driver::submit(
        |command| client.submit_command(command),
        command_request::Action::StartBuild(StartBuild {
            sprint: true,
            profile: profile.clone(),
        }),
        "command failed",
    )
    .await
    {
        Ok(()) => {
            *build_requested = true;
            None
        }
        Err(error) => {
            if profile.is_none() {
                // Without the option the behaviour is unchanged.
                Some(HeadlessOutcome::Failed(error))
            } else if error.starts_with(NO_TASK_FILE) {
                // Nothing to run, whatever the (possibly stale) queue still lists.
                Some(HeadlessOutcome::Completed)
            } else if error.starts_with(NO_PENDING_TASKS) {
                // The file was read, so the attach reconciled the queue with it:
                // anything unfinished is a line the engine cannot run.
                if all_done(app, done) {
                    Some(HeadlessOutcome::Completed)
                } else {
                    Some(HeadlessOutcome::Failed(error))
                }
            } else if error == BUILD_ALREADY_RUNNING {
                let name = profile.as_deref().unwrap_or_default();
                Some(HeadlessOutcome::Busy(format!(
                    "cannot apply profile \"{name}\": a build is already running on the engine; it is left running"
                )))
            } else {
                Some(HeadlessOutcome::Refused(error))
            }
        }
    }
}

/// Every task in the store is done: per the latest `TasksChanged`, or per the locally
/// recorded completions when that list lags the final `PhaseChanged`.
fn all_done(app: &App, done: &[String]) -> bool {
    app.run.tasks.iter().all(|t| t.done)
        || app
            .run
            .tasks
            .iter()
            .filter(|t| !t.done)
            .all(|t| done.contains(&t.id))
}

/// The shared exit path: the last partial line is terminated, so whatever the caller
/// prints next starts on a fresh line.
fn exit<W: Write>(
    out: &mut W,
    app: &mut App,
    printer: &mut Printer,
    outcome: HeadlessOutcome,
) -> HeadlessOutcome {
    // Drain only when the flush added a line: `finish` (after a shutdown note)
    // forgets the streamed tail, so an unconditional drain would repeat the
    // last line.
    if app.run.output.flush_partial() {
        let _ = printer.drain(out, app);
    }
    let _ = printer.finish(out);
    outcome
}

/// Streams the output frame's lines to a writer as they are built: completed lines
/// are written whole, the still-streaming last line is written in tail deltas, so
/// what arrives on the writer matches what the frame displays at every moment.
/// With a theme, every written piece is wrapped in the line kind's theme colour,
/// the agent's name inside a line included (T117.1); without a theme the bytes
/// are the plain text. Name-bearing lines are only ever opened by a push, never
/// by a streaming append, so they are always written whole.
#[derive(Default)]
struct Printer {
    /// The theme whose colours wrap the output, or `None` for plain output.
    theme: Option<Theme>,
    /// Lines already written whole, with their newline. This is an absolute index
    /// (evicted + position) to handle the pane's line-limit eviction correctly.
    printed: usize,
    /// What has already been written of the current (last) line, without a newline.
    /// Always the plain text: the colour escapes reach the writer but never this
    /// buffer, so the delta logic keeps comparing plain text against plain text.
    partial: String,
}

impl Printer {
    /// Writes everything new in `app`'s output lines. Completed lines never mutate
    /// (`Pane::append` only extends the last line while it is open), so the line at
    /// `printed` is final once a newer one exists behind it.
    fn drain<W: Write>(&mut self, out: &mut W, app: &App) -> std::io::Result<()> {
        let lines = &app.run.output.lines;
        let evicted = app.run.output.evicted();

        // Handle eviction: if printed < evicted, we've been evicted past our position
        if self.printed < evicted {
            self.printed = evicted;
            self.partial.clear();
        }

        // Convert absolute printed to relative index
        let mut pos = self.printed.saturating_sub(evicted);

        // Write all completed lines (all lines except the last one)
        // Use the same logic as before but with relative indexing
        while pos + 1 < lines.len() {
            self.complete(out, &lines[pos])?;
            pos += 1;
            self.printed += 1; // Keep absolute index updated
        }

        // Handle the streaming line (last line)
        if let Some(last) = lines.back() {
            let text = &last.text;
            let kind = last.kind;
            if self.partial.is_empty() {
                if !text.is_empty() {
                    out.write_all(self.wrap(text, kind).as_bytes())?;
                    out.flush()?;
                    self.partial = text.clone();
                }
            } else if let Some(tail) = text.strip_prefix(self.partial.as_str()) {
                if !tail.is_empty() {
                    out.write_all(self.wrap(tail, kind).as_bytes())?;
                    out.flush()?;
                }
                self.partial = text.clone();
            } else {
                // Not a prefix anymore (defensive): the line is rewritten whole.
                if !text.is_empty() {
                    out.write_all(self.wrap(text, kind).as_bytes())?;
                    out.flush()?;
                }
                self.partial = text.clone();
            }
        }
        Ok(())
    }

    /// Writes one completed line: the part of it not written yet, then the newline.
    fn complete<W: Write>(&mut self, out: &mut W, line: &OutLine) -> std::io::Result<()> {
        match line.text.strip_prefix(self.partial.as_str()) {
            Some(tail) if !tail.is_empty() => {
                // Nothing of this line was streamed before: it is written whole.
                let bytes = if self.partial.is_empty() {
                    self.wrap(&line.text, line.kind).into_owned()
                } else {
                    self.wrap(tail, line.kind).into_owned()
                };
                out.write_all(bytes.as_bytes())?
            }
            Some(_) => {}
            None => out.write_all(self.wrap(&line.text, line.kind).as_bytes())?,
        }
        out.write_all(b"\n")?;
        self.partial.clear();
        Ok(())
    }

    /// Terminates the still-streaming last line, so it is never left unflushed. The
    /// line counts as printed from here on: a later drain must not write it again.
    fn finish<W: Write>(&mut self, out: &mut W) -> std::io::Result<()> {
        if !self.partial.is_empty() {
            out.write_all(b"\n")?;
            out.flush()?;
            self.partial.clear();
            self.printed += 1;
        }
        Ok(())
    }

    /// One line that is not agent output (the engine's shutdown notice): the
    /// streaming line is terminated first so the note stands on its own.
    fn note<W: Write>(&mut self, out: &mut W, text: String) -> std::io::Result<()> {
        self.finish(out)?;
        out.write_all(self.wrap(&text, LineKind::Notice).as_bytes())?;
        out.write_all(b"\n")?;
        out.flush()
    }

    /// Wraps one written piece in the line kind's theme colour: the colour prefix,
    /// the plain text, a trailing reset. `Text` lines and a colourless printer
    /// return the text unchanged. Every wrapped piece ends with a reset, so a
    /// flush mid-line never leaves the terminal's colour state dangling.
    fn wrap<'a>(&self, text: &'a str, kind: LineKind) -> std::borrow::Cow<'a, str> {
        let Some(theme) = self.theme else {
            return std::borrow::Cow::Borrowed(text);
        };
        if kind == LineKind::Text {
            return std::borrow::Cow::Borrowed(text);
        }
        let styled = crossterm::style::style(text).with(term_color(Theme::line_color(theme, kind)));
        let styled = if kind == LineKind::Heading {
            styled.attribute(crossterm::style::Attribute::Bold)
        } else {
            styled
        };
        std::borrow::Cow::Owned(styled.to_string())
    }
}

/// Converts a render colour to the terminal colour: the two crates disagree on
/// naming -- ratatui's plain names are the standard 0-7 colours while crossterm's
/// are the bright 8-15 variants -- so the mapping is spelled out to keep the
/// streamed colours identical to the frame's.
fn term_color(color: ratatui::style::Color) -> crossterm::style::Color {
    use crossterm::style::Color as T;
    use ratatui::style::Color as R;
    match color {
        R::Reset => T::Reset,
        R::Black => T::Black,
        R::Red => T::DarkRed,
        R::Green => T::DarkGreen,
        R::Yellow => T::DarkYellow,
        R::Blue => T::DarkBlue,
        R::Magenta => T::DarkMagenta,
        R::Cyan => T::DarkCyan,
        R::Gray => T::Grey,
        R::DarkGray => T::DarkGrey,
        R::LightRed => T::Red,
        R::LightGreen => T::Green,
        R::LightYellow => T::Yellow,
        R::LightBlue => T::Blue,
        R::LightMagenta => T::Magenta,
        R::LightCyan => T::Cyan,
        R::White => T::White,
        R::Rgb(r, g, b) => T::Rgb { r, g, b },
        R::Indexed(i) => T::AnsiValue(i),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use patok_core::event::{AgentEvent, Phase, Snapshot};
    use patok_core::task::Task;

    fn app_with_one_task() -> App {
        // Headless keeps the labelled stream (T29.1), so the helper builds
        // the app in `Labelled` mode: `[2] tail` still holds.
        App::with_main_stream(
            Snapshot {
                project_dir: String::new(),
                phase: Phase::Startup,
                tasks: vec![Task {
                    id: "T1.1".into(),
                    origin: Some('T'),
                    description: String::new(),
                    done: false,
                    line: 1,
                    raw: String::new(),
                }],
                current_task: None,
                planning: false,
                discovering: false,
                provider: String::new(),
                model: String::new(),
                settings: Default::default(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: Default::default(),
                model_catalog: Vec::new(),
                soft_stop_pending: false,
                recent: vec![],
            },
            "test".into(),
            crate::app::MainStream::Labelled,
        )
    }

    /// A text line written in deltas completes without duplication.
    #[test]
    fn streamed_line_is_written_in_deltas() {
        let mut app = app_with_one_task();
        let mut out = Vec::new();
        let mut printer = Printer::default();
        for chunk in ["hello", " world", "!"] {
            app.apply(EngineEvent::Agent {
                event: AgentEvent::TextDelta { text: chunk.into() },
                slot: None,
            });
            printer.drain(&mut out, &app).unwrap();
        }
        app.apply(EngineEvent::TaskFinished {
            id: "T1.1".into(),
            outcome: TaskOutcome::Done,
            commit: None,
        });
        printer.drain(&mut out, &app).unwrap();
        printer.finish(&mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "hello world!\n✔ T1.1 done\n"
        );
    }

    /// With a theme, the deltas are wrapped in the line kinds' colours without
    /// being duplicated: the `Text` deltas stay escape-free, the completed status
    /// line carries its colour prefix and trailing reset, and no text is written
    /// twice.
    #[test]
    fn colored_lines_are_wrapped_and_deltas_are_not_duplicated() {
        let mut app = app_with_one_task();
        let mut out = Vec::new();
        let mut printer = Printer {
            theme: Some(Theme::DARK),
            ..Printer::default()
        };
        for chunk in ["hello", " world", "!"] {
            app.apply(EngineEvent::Agent {
                event: AgentEvent::TextDelta { text: chunk.into() },
                slot: None,
            });
            printer.drain(&mut out, &app).unwrap();
        }
        app.apply(EngineEvent::TaskFinished {
            id: "T1.1".into(),
            outcome: TaskOutcome::Done,
            commit: None,
        });
        printer.drain(&mut out, &app).unwrap();
        printer.finish(&mut out).unwrap();
        let buffer = String::from_utf8(out).unwrap();
        // The text line is a `Text` line: exactly the plain deltas, no escapes.
        let (text, status) = buffer
            .split_once('\n')
            .expect("the streamed line precedes the status line");
        assert_eq!(text, "hello world!", "buffer: {buffer:?}");
        assert!(
            !text.contains('\x1b'),
            "the Text line must stay plain: {text:?}"
        );
        // The status line is wrapped in its kind's theme colour and ends with
        // the colour reset before the newline. (The done line's kind resolves
        // to the dark theme's yellow in this snapshot: SGR 38;5;3.)
        assert!(
            status.starts_with("\x1b[38;5;3m"),
            "the status line carries its theme colour: {status:?}"
        );
        assert!(
            status.contains("✔ T1.1 done"),
            "the plain text survives the wrapping: {status:?}"
        );
        assert!(
            status.ends_with("\x1b[39m\n") || status.ends_with("\x1b[0m\n"),
            "the status line ends with a colour reset: {status:?}"
        );
        // The deltas were never written twice.
        assert_eq!(buffer.matches("hello").count(), 1, "buffer: {buffer:?}");
        assert_eq!(buffer.matches("T1.1 done").count(), 1, "buffer: {buffer:?}");
    }

    /// A line that names an agent (T117.1) wears the line kind's colour in
    /// full, the agent's name included — the fixated name colour reaches only
    /// the output frame title. Checked on every built-in theme. A colourless
    /// printer writes the raw text unchanged.
    #[test]
    fn agent_name_lines_wear_the_kind_colour() {
        use patok_config::{THEME_KEYS, Theme as ThemeKey};

        let mut app = app_with_one_task();
        app.apply(EngineEvent::AgentStarted {
            agent: "builder".into(),
            provider: "mock".into(),
            model: None,
            prompt: String::new(),
            slot: None,
        });
        // Every built-in theme: the whole line is one kind-coloured piece and
        // the newline, so no agent-name colour appears anywhere.
        for name in THEME_KEYS {
            let key = ThemeKey::parse(name).expect("THEME_KEYS holds valid names");
            let theme = Theme::resolve(key, Some(true));
            let mut out = Vec::new();
            let mut printer = Printer {
                theme: Some(theme),
                ..Printer::default()
            };
            printer.drain(&mut out, &app).unwrap();
            printer.finish(&mut out).unwrap();
            let whole = crossterm::style::style("Builder started (mock)")
                .with(term_color(Theme::line_color(theme, LineKind::Status)))
                .to_string();
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("{whole}\n"),
                "the whole line wears the kind colour on {key:?}"
            );
        }

        // Plain: no escapes at all.
        let mut out = Vec::new();
        let mut printer = Printer::default();
        printer.drain(&mut out, &app).unwrap();
        printer.finish(&mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "Builder started (mock)\n");
    }

    /// Exit after a shutdown note must not repeat the last line, and a partial
    /// multi-agent line still comes out.
    #[test]
    fn exit_flushes_partial_lines_without_repeating_printed_ones() {
        let mut app = app_with_one_task();
        let mut printer = Printer::default();
        let mut out = Vec::new();
        app.apply(EngineEvent::Agent {
            event: AgentEvent::Text {
                text: "done".into(),
            },
            slot: None,
        });
        printer.drain(&mut out, &app).unwrap();
        printer.note(&mut out, "stopping".into()).unwrap();
        exit(&mut out, &mut app, &mut printer, HeadlessOutcome::Completed);
        assert_eq!(String::from_utf8_lossy(&out), "done\nstopping\n");

        app.apply(EngineEvent::Agent {
            event: AgentEvent::TextDelta {
                text: "tail".into(),
            },
            slot: Some(patok_core::event::AgentSlot::Agent(2)),
        });
        exit(&mut out, &mut app, &mut printer, HeadlessOutcome::Completed);
        assert_eq!(String::from_utf8_lossy(&out), "done\nstopping\n[2] tail\n");
    }

    /// T29.3: the engine's waiting line is printed by headless output
    /// (SPEC section 7), unlabelled like every orchestrator-origin line.
    #[test]
    fn the_waiting_line_is_printed() {
        let mut app = app_with_one_task();
        let mut out = Vec::new();
        let mut printer = Printer::default();
        app.apply(EngineEvent::AwaitingMembers { count: 2 });
        printer.drain(&mut out, &app).unwrap();
        printer.finish(&mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Waiting for 2 sub-agents to finish…\n"
        );
    }
}
