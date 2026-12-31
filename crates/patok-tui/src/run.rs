//! The shell's driver: terminal setup and the event loop merging keyboard input, the engine's
//! update stream and a tick.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use crossterm::event::{Event as TermEvent, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures::future::BoxFuture;
use futures::{Stream, StreamExt};
use patok_config::{SettingValue, Theme as ThemeKey};
use patok_core::event::Snapshot;
use patok_core::settings::ProfileAction;
use patok_proto::engine_client::EngineClient;
use patok_proto::{
    AddTasks, AddTasksKind, AttachRequest, CancelSoftStop, CommandRequest, EditTask, IndentTask,
    InjectTask, MoveTask, OutdentTask, RemoveTask, RunDiscovery, SettingsChange, ShutdownRequest,
    StartBuild, command_request, engine_update, move_task::Direction as MoveDirection,
    shutdown_request, shutdown_update,
};
use ratatui::backend::Backend;
use ratatui::layout::Rect;
use ratatui::{DefaultTerminal, Terminal};
use tonic::Streaming;
use tonic::transport::Channel;

use crate::app::{Action, App, QueueRun, RESTART_PENDING, StopButtons, TaskChange};
use crate::driver::CommandCall;
use crate::driver::Update;
use crate::hit::{chip_clicked, left_click_in};
use crate::interactive::PtyEvent;
use crate::overlay::Schema;
use crate::settings::{ShellSettings, to_proto};
use crate::ui;
use crate::view::FrameFocus;

const TICK: Duration = Duration::from_millis(100);
/// Config files are polled every ~20 ticks, about 2 seconds, like the task file
///.
const CONFIG_FILE_POLL_TICKS: u32 = 20;

/// Copies both settings and overrides from ShellSettings into the app.
fn mirror_shell_settings(app: &mut App, shell_settings: &ShellSettings) {
    app.tui = shell_settings.settings().clone();
    app.set_overrides(Schema::Tui, shell_settings.overrides().clone());
}

/// How the shell session ended.
#[derive(Debug)]
pub enum Outcome {
    /// The engine stopped (requested here, elsewhere, or by itself).
    EngineStopped { reason: String, completed: usize },
    /// The shell left; the engine keeps running.
    Detached { completed: usize },
}

/// Starts a fresh engine (after the old one has exited) and connects to it.
pub type Spawner =
    Arc<dyn Fn() -> BoxFuture<'static, anyhow::Result<EngineClient<Channel>>> + Send + Sync>;

/// XTerm's modifyOtherKeys mode (T65.1): level 2 makes terminals without the
/// kitty keyboard protocol encode modified keys as CSI u sequences, so
/// modified keys such as Shift-Tab and Shift+letter, and modified keys passed
/// through to the interactive terminal, arrive with their modifiers. 0 resets
/// the mode.
struct ModifyOtherKeys(u8);

impl crossterm::Command for ModifyOtherKeys {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        if self.0 == 0 {
            write!(f, "\x1b[>4m")
        } else {
            write!(f, "\x1b[>{};{}m", 4, self.0)
        }
    }

    // Windows reports Shift natively, so the ANSI path needs no WinAPI work.
    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Attaches to the engine and runs the interactive UI until the user leaves or the engine exits.
/// `spawn` backs the restart command; `project_dir` locates the project-local config file.
pub async fn run(
    mut client: EngineClient<Channel>,
    spawn: Spawner,
    project_dir: PathBuf,
) -> anyhow::Result<Outcome> {
    let (mut app, updates) = attach(&mut client, crate::app::MainStream::Shell).await?;
    // The project facts behind the idle scenario are scanned before the first
    // frame renders.
    app.project_status = probe_status(&project_dir).await;

    let mut terminal = ratatui::init();
    // Keyboard encoding (T62.1, T65.1): the kitty flags make kitty-capable
    // terminals encode every key press as a CSI u sequence, so modified keys
    // arrive with their modifiers. Terminals without the kitty protocol
    // ignore that push, so XTerm's modifyOtherKeys level 2 is enabled too --
    // xterm, VTE, iTerm2 and friends then encode modified keys as CSI u as
    // well. The alternate-keys flag makes kitty-capable terminals report the
    // shifted character for the user's layout (`A`, `!`, `:`), which crossterm
    // then delivers without SHIFT. Tab has no shifted form, so Shift-Tab
    // still arrives with SHIFT. Terminals that report only the base key are
    // covered by the normalization in `keys`. The dialog's Enter submits
    // whatever its modifiers.
    let _ = crossterm::execute!(
        std::io::stdout(),
        ModifyOtherKeys(2),
        crossterm::event::PushKeyboardEnhancementFlags(
            crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | crossterm::event::KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                | crossterm::event::KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
        ),
        crossterm::event::EnableBracketedPaste,
        crossterm::event::EnableMouseCapture
    );
    let result = event_loop(
        &mut terminal,
        &mut app,
        &mut client,
        updates,
        &spawn,
        &project_dir,
    )
    .await;
    // Every way out of the loop (detach, quit's engine stop, a lost
    // connection, an error) ends the embedded session here, killing the
    // child's process group before the host terminal is restored.
    app.close_terminal();
    let _ = crossterm::execute!(
        std::io::stdout(),
        ModifyOtherKeys(0),
        crossterm::event::PopKeyboardEnhancementFlags,
        crossterm::event::DisableBracketedPaste,
        crossterm::event::DisableMouseCapture
    );
    ratatui::restore();
    result
}

/// Attaches and builds the shell state from the engine's first (info) message. Shared
/// with the headless driver, so both attach through the identical snapshot decode.
/// `main_stream` (T29.1) selects how slotted multi-agent output reaches the main
/// stream: the interactive shell filters member output onto its tabs, headless
/// keeps the labelled stream.
pub(crate) async fn attach(
    client: &mut EngineClient<Channel>,
    main_stream: crate::app::MainStream,
) -> anyhow::Result<(App, Streaming<patok_proto::EngineUpdate>)> {
    let mut updates = client
        .attach(AttachRequest {
            shell_version: env!("CARGO_PKG_VERSION").to_string(),
            observer: false,
        })
        .await
        .map_err(|status| anyhow!("{}", status.message()))?
        .into_inner();

    // The first update is always the engine info; the first frame renders from it.
    let first = updates
        .message()
        .await?
        .context("the engine closed the connection during attach")?;
    let Some(engine_update::Payload::Info(info)) = first.payload else {
        anyhow::bail!("the engine did not start with its info message");
    };
    let snapshot =
        Snapshot::from_state(&info.snapshot.context("attach carried no snapshot")?.state)
            .context("unreadable engine snapshot")?;
    let mut app = App::with_main_stream(snapshot, info.engine_version, main_stream);
    app.check_version(env!("CARGO_PKG_VERSION"));
    Ok((app, updates))
}

/// The restart command: soft-stop handshake, fresh engine, reattach. The shell stays open.
/// This is [`restart_with_input`] with no input source, so the drain below
/// never sees a key and the restart always runs to completion. It exists only
/// on the test surface (like its re-export in `lib.rs`): the event loop calls
/// [`restart_with_input`] directly, with the key stream as the input.
#[cfg(any(test, feature = "test-support"))]
pub async fn restart<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    client: &mut EngineClient<Channel>,
    updates: &mut Streaming<patok_proto::EngineUpdate>,
    spawn: &Spawner,
) -> anyhow::Result<()>
where
    B::Error: Send + Sync + 'static,
{
    restart_with_input(
        terminal,
        app,
        client,
        updates,
        spawn,
        futures::stream::pending(),
    )
    .await?;
    Ok(())
}

/// The restart command that reads input while it drains the soft stop (SPEC
/// section 14, T20.6). The event loop awaits the restart inline, so without
/// reading input here the button bar's detach button -- and the `d` key --
/// would be dead for the whole restart. Returns `Ok(true)` when the input
/// asked to detach -- a non-release `d` without Ctrl, Ctrl+C, a click on the
/// detach chip, or a closed or errored input stream, matching the main loop --
/// and `Ok(false)` when the restart ran to completion.
pub async fn restart_with_input<B: Backend, S>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    client: &mut EngineClient<Channel>,
    updates: &mut Streaming<patok_proto::EngineUpdate>,
    spawn: &Spawner,
    mut input: S,
) -> anyhow::Result<bool>
where
    B::Error: Send + Sync + 'static,
    S: Stream<Item = std::io::Result<TermEvent>> + Unpin,
{
    // Draw once before the first request: the drains below only redraw on
    // progress updates and input events, so the restart message the `r` arm
    // set -- with its detach button -- would never show without this draw.
    terminal.draw(|frame| ui::render(frame, app))?;
    // A SOFT stop only winds the build loop down (the engine keeps serving), so a
    // second, NOW shutdown makes the old process actually exit before the fresh
    // one binds the socket. Nothing runs anymore at that point, so the NOW stop
    // lands while the engine is idle -- the true quit, not an interrupt.
    for scope in [shutdown_request::Scope::Soft, shutdown_request::Scope::Now] {
        let mut progress = client
            .shutdown(ShutdownRequest {
                scope: scope as i32,
            })
            .await
            .context("could not request engine shutdown")?
            .into_inner();
        // The drain draws render with a fresh clock, so the timer does not sit on
        // the stale tick from before the restart.
        app.clock.now.set(Instant::now());
        if scope == shutdown_request::Scope::Soft {
            // The soft drain listens to input as well as the progress stream
            // (biased: input first), redrawing after each event, so the detach
            // button and the `d` key work while the restart lasts. Only the
            // soft drain reads input: the Now stop lands while the engine is
            // idle and finishes immediately.
            loop {
                tokio::select! {
                    biased;
                    event = input.next() => match event {
                        Some(Ok(TermEvent::Key(key))) => {
                            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                            if key.kind != KeyEventKind::Release
                                && ((key.code == KeyCode::Char('d') && !ctrl)
                                    || (key.code == KeyCode::Char('c') && ctrl))
                            {
                                return Ok(true);
                            }
                            // Every other key is dropped: the fresh app the
                            // restart builds starts empty, so keys pressed
                            // during the restart are no longer replayed into
                            // it.
                            terminal.draw(|frame| ui::render(frame, app))?;
                        }
                        Some(Ok(TermEvent::Mouse(mouse))) => {
                            if chip_clicked(&mouse, app.layout.detach_chip.get()) {
                                return Ok(true);
                            }
                            if left_click_in(&mouse, app.layout.message_close.get()) {
                                // The message frame's [x] button: it only hides
                                // the message and changes no other state, like
                                // in the main loop.
                                app.status = None;
                            }
                            terminal.draw(|frame| ui::render(frame, app))?;
                        }
                        Some(Ok(_)) => {
                            // Pastes, resizes and focus events are dropped like
                            // the other keys; the redraw picks up a resize.
                            terminal.draw(|frame| ui::render(frame, app))?;
                        }
                        // A closed or errored input stream detaches too,
                        // matching the main loop's input branch.
                        Some(Err(_)) | None => return Ok(true),
                    },
                    update = progress.message() => match update {
                        Ok(Some(_)) => {
                            // R20.8: the message keeps saying the engine is
                            // restarting for the whole soft-stop phase -- the
                            // engine's progress and Complete texts are not
                            // shown here. Another client cancelling the soft
                            // stop does not stop the restart either, since the
                            // Now stop still follows. Re-assigning on every
                            // update also re-shows a message hidden with [x],
                            // like `shutdown_progress` does.
                            app.status = Some(RESTART_PENDING.into());
                            terminal.draw(|frame| ui::render(frame, app))?;
                        }
                        Ok(None) => break,
                        Err(status) => {
                            return Err(status)
                                .context("lost the engine connection while restarting");
                        }
                    },
                }
            }
            // The soft stop finished: the restart's detach button disappears
            // before the Now stop and the spawn (T20.6).
            app.run.stop_buttons = None;
        } else {
            while let Some(update) = progress
                .message()
                .await
                .context("lost the engine connection while restarting")?
            {
                app.status = Some(update.message);
                terminal.draw(|frame| ui::render(frame, app))?;
            }
        }
    }
    app.status = Some("Starting a fresh engine...".into());
    terminal.draw(|frame| ui::render(frame, app))?;
    *client = spawn().await.context("could not start a fresh engine")?;
    let (mut fresh, fresh_updates) = attach(client, crate::app::MainStream::Shell).await?;
    fresh.run.completed = app.run.completed;
    fresh.status = Some("Engine restarted.".into());
    // A restart is not a close path: the interactive session belongs to the
    // shell, so it moves into the fresh app. The empty modal stack there
    // keeps it minimized.
    fresh.terminal = app.terminal.take();
    *app = fresh;
    *updates = fresh_updates;
    // The fresh engine may see a different project state; rescan before drawing.
    let dir = std::path::PathBuf::from(app.project.clone());
    app.project_status = probe_status(&dir).await;
    Ok(false)
}

/// Scans the project's files off the render path; a failed scan leaves whatever
/// the app already held.
async fn probe_status(dir: &std::path::Path) -> patok_core::scenario::ProjectScan {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || patok_core::scenario::scan_project(&dir))
        .await
        .unwrap_or_default()
}

/// What running one shutdown-family action left the event loop with.
enum ShutdownFlow {
    /// The loop returns this outcome: the shell leaves, the engine keeps
    /// running.
    Detach(Outcome),
    /// A shutdown was requested; the caller stores this pair and its
    /// `next_shutdown` branch polls it. The stream is boxed to keep the enum
    /// small.
    Pending(
        shutdown_request::Scope,
        Box<Streaming<patok_proto::ShutdownUpdate>>,
    ),
    /// Keep looping as before: the action was not a shutdown-family one, or an
    /// interrupt hit an engine that is already exiting -- the pending
    /// shutdown stream finishes the cleanup.
    Keep,
}

/// The shutdown RPC's result, as the shared dispatch asks the engine for it.
type ShutdownCall = Result<tonic::Response<Streaming<patok_proto::ShutdownUpdate>>, tonic::Status>;

/// The status line the driver shows while an interrupt runs: the true quit's
/// stopping message while idle, the keep-running notice otherwise.
fn interrupt_status(app: &App) -> String {
    if app.is_idle() {
        "Stopping the engine...".to_string()
    } else {
        "Interrupting -- the current task is cancelled and the app keeps running.".to_string()
    }
}

/// Runs one shutdown-family action's dispatch (T143.1): the one dispatch
/// [`dispatch_action`] routes `Detach`, `Quit` and `Interrupt` through, so a
/// click runs exactly its key's flow. `request` is
/// the shutdown RPC, a generic function instead of a concrete `EngineClient`,
/// so tests pass fakes; the event loop needs a terminal and a live engine,
/// and tonic's `Streaming` has no public constructor, so the Ok paths stay
/// covered by the e2e protocol tests.
async fn run_shutdown_family<Req, Fut>(
    app: &mut App,
    action: &Action,
    request: Req,
) -> anyhow::Result<ShutdownFlow>
where
    Req: FnOnce(shutdown_request::Scope) -> Fut,
    Fut: std::future::Future<Output = ShutdownCall>,
{
    match action {
        // The `d` key: the shell leaves, the engine keeps running.
        Action::Detach => Ok(ShutdownFlow::Detach(Outcome::Detached {
            completed: app.run.completed,
        })),
        // A quit (the first `q` while busy): a SOFT-scope shutdown -- the
        // current task finishes, no further task starts, the engine keeps
        // running and the shell stays open. The app state already carries the
        // pending-stop status, so it is left alone; a transport failure
        // propagates with the `q` key's message.
        Action::Quit => {
            let stream = request(shutdown_request::Scope::Soft)
                .await
                .context("could not request engine shutdown")?
                .into_inner();
            // R20.9: the engine accepted the soft stop, so one is really pending.
            shutdown_accepted(app, shutdown_request::Scope::Soft);
            Ok(ShutdownFlow::Pending(
                shutdown_request::Scope::Soft,
                Box::new(stream),
            ))
        }
        // An interrupt (the second `q`, or the interrupt choice of the stop
        // dialog): cancel the current task and stop the build loop without
        // waiting. While idle (the plain `q`) it is the true quit: the engine
        // exits and the shell ends with it. A failed request is tolerated:
        // the engine is likely already exiting (the soft-stop stream is still
        // draining), so the loop keeps polling that stream instead of failing
        // the shell.
        Action::Interrupt => {
            app.status = Some(interrupt_status(app));
            match request(shutdown_request::Scope::Now).await {
                Ok(stream) => {
                    // R20.9: an accepted NOW stop replaces any pending soft stop.
                    shutdown_accepted(app, shutdown_request::Scope::Now);
                    Ok(ShutdownFlow::Pending(
                        shutdown_request::Scope::Now,
                        Box::new(stream.into_inner()),
                    ))
                }
                Err(status) => {
                    app.status = Some(format!("interrupt failed: {}", status.message()));
                    // R20.9: the buttons follow the stop that is really
                    // pending -- a soft stop the failed interrupt did not
                    // replace keeps its buttons, an in-flight NOW stop has none.
                    app.run.stop_buttons =
                        app.run.soft_stop_pending.then_some(StopButtons::SoftStop);
                    Ok(ShutdownFlow::Keep)
                }
            }
        }
        _ => Ok(ShutdownFlow::Keep),
    }
}

/// Records an accepted shutdown request (R20.9): a SOFT accept means a soft
/// stop is really pending from now on, a NOW accept replaces it. Its own
/// function so the transition is unit-testable -- tonic's `Streaming` has no
/// public constructor, so the Ok paths of [`run_shutdown_family`] cannot run
/// in tests.
fn shutdown_accepted(app: &mut App, scope: shutdown_request::Scope) {
    app.run.soft_stop_pending = scope == shutdown_request::Scope::Soft;
    // D22.1: this shell now holds a shutdown stream of its own, so a
    // `SoftStopChanged` that ends the stop must not clear its message
    // before the stream's `Complete` update arrives.
    app.run.own_shutdown_stream = true;
}

/// Whether the shared submit dispatch consumed the action.
enum SubmitFlow {
    /// The action was one of the submit family and its flow ran.
    Handled,
    /// Not a submit-family action: the caller's own arms handle it.
    Keep,
}

/// Asks the engine to discover a provider's models (T8.1): the model picker opened for a
/// provider with no discovered models. The picker stays open and follows the catalog
/// events; a rejection or transport failure lands in the status bar.
async fn discover_models<Req, Fut>(app: &mut App, provider: &str, submit: Req)
where
    Req: FnOnce(CommandRequest) -> Fut,
    Fut: std::future::Future<Output = CommandCall>,
{
    if let Err(error) = crate::driver::submit(
        submit,
        patok_wire::discover_models_to_proto(provider),
        "model discovery failed",
    )
    .await
    {
        app.status = Some(error);
    }
}

/// Sends a task-list change (T4.2) as its engine command; on accept the cursor
/// follows the changed task, a rejection (the engine's reason) lands in the status bar.
async fn change_task<Req, Fut>(app: &mut App, id: &str, change: TaskChange, submit: Req)
where
    Req: FnOnce(CommandRequest) -> Fut,
    Fut: std::future::Future<Output = CommandCall>,
{
    let id_s = id.to_string();
    let mv = |direction: MoveDirection| {
        command_request::Action::MoveTask(MoveTask {
            id: id_s.clone(),
            direction: direction as i32,
        })
    };
    let action = match change {
        TaskChange::Remove => command_request::Action::RemoveTask(RemoveTask { id: id_s.clone() }),
        TaskChange::MoveUp => mv(MoveDirection::Up),
        TaskChange::MoveDown => mv(MoveDirection::Down),
        TaskChange::Indent => command_request::Action::IndentTask(IndentTask { id: id_s.clone() }),
        TaskChange::Outdent => {
            command_request::Action::OutdentTask(OutdentTask { id: id_s.clone() })
        }
    };
    match crate::driver::submit(submit, action, "task change failed").await {
        Ok(()) => app.on_task_changed(id, change),
        Err(error) => app.status = Some(error),
    }
}

/// Sends a profile command (T8.3) through the engine's existing profile
/// command, modelled on [`change_task`]: a rejection lands on the overlay's
/// status line (the status bar with the overlay closed), and on success the
/// status clears; a `Select` also updates the app's profile right away, so a
/// quick second keypress cycles from the new value instead of waiting for the
/// engine's `ProfilesChanged` broadcast. The role rows follow through the
/// existing `ConfigChanged` → `sync_readout` path.
async fn change_profile<Req, Fut>(app: &mut App, action: ProfileAction, submit: Req)
where
    Req: FnOnce(CommandRequest) -> Fut,
    Fut: std::future::Future<Output = CommandCall>,
{
    let Some(request) = patok_wire::profile_to_proto(action.clone()) else {
        return;
    };
    match crate::driver::submit(submit, request, "profile change failed").await {
        Ok(()) => {
            app.overlay.status = None;
            if let ProfileAction::Select(profile) = action {
                app.profile = profile;
            }
        }
        Err(error) => app.on_settings_rejected(error),
    }
}

/// Runs one submit-family action's dispatch (T144.1): the one dispatch
/// [`dispatch_action`] routes `SubmitTasks`,
/// `InjectTask` and `EditTask` through, so a click on the add-task dialog's
/// primary footer button runs exactly its Enter key's flow. `ResearchQueue`
/// left the family in T5.5 (it now comes from main-screen Enter, not the
/// dialog; see [`research_queue`]) and `SaveBrief` was removed. `submit` is the submit RPC, a generic
/// function instead of a concrete `EngineClient`, so tests pass fakes (the
/// Ok paths are unit-testable here: `CommandResponse` is a plain message).
async fn run_submit_family<Req, Fut>(app: &mut App, action: &Action, submit: Req) -> SubmitFlow
where
    Req: FnOnce(CommandRequest) -> Fut,
    Fut: std::future::Future<Output = CommandCall>,
{
    match action {
        // The add-task dialog's submit with text: the planner expands the
        // user's request into appended T tasks.
        Action::SubmitTasks(request) => {
            add_tasks(app, submit, request.clone(), AddTasksKind::AddTasksPlanner).await;
        }
        // The add dialog's plain add (T5.2, routed through the engine): the
        // engine normalizes the typed text into a
        // well-formed unchecked task line -- adding the checkbox and the
        // next `T<N>.1` id when missing -- and appends it to TASKS.md under
        // its task-file lock, so the append never interleaves with the
        // engine's own rewrites and the engine reconciles the queue right
        // away -- even mid-build, since the lock is never held across an
        // agent session. The dialog closes with the focus back on the task
        // list; a rejection keeps it open on the input with the error.
        Action::InjectTask(text) => {
            match crate::driver::submit(
                submit,
                command_request::Action::InjectTask(InjectTask { text: text.clone() }),
                "inject failed",
            )
            .await
            {
                Ok(()) => app.on_task_added(),
                Err(error) => {
                    app.on_submit_failed(format!("could not append to TASKS.md: {error}"));
                }
            }
        }
        // The edit dialog's confirm (T4.3): the engine replaces the task's
        // description; the dialog closes on accept and stays open with the
        // engine's reason on a rejection.
        Action::EditTask { id, description } => {
            match crate::driver::submit(
                submit,
                command_request::Action::EditTask(EditTask {
                    id: id.clone(),
                    description: description.clone(),
                }),
                "edit failed",
            )
            .await
            {
                Ok(()) => app.on_task_edited(),
                Err(error) => {
                    app.on_submit_failed(format!("could not edit task {id}: {error}"));
                }
            }
        }
        _ => return SubmitFlow::Keep,
    }
    SubmitFlow::Handled
}

/// Sends the add-tasks command with the run's `kind` (the planner for a user
/// request; the queue-creation run is [`research_queue`]). The submit RPC is
/// a generic function instead of a concrete `EngineClient`, so the dispatch
/// tests pass fakes.
async fn add_tasks<Req, Fut>(app: &mut App, submit: Req, request: String, kind: AddTasksKind)
where
    Req: FnOnce(CommandRequest) -> Fut,
    Fut: std::future::Future<Output = CommandCall>,
{
    match crate::driver::submit(
        submit,
        command_request::Action::AddTasks(AddTasks {
            request,
            kind: kind as i32,
        }),
        "add failed",
    )
    .await
    {
        Ok(()) => app.on_tasks_submitted(),
        Err(error) => app.on_submit_failed(error),
    }
}

/// Starts the research agent's queue-creation run (T69.1) from main-screen
/// Enter in the NeedsQueue scenario (moved from the add dialog's empty
/// submit, T5.5): the run streams into the output frame, which takes the
/// focus; a rejection lands in the status bar like Enter's other actions.
/// It does not go through `on_tasks_submitted`, which would clear the add
/// dialog's saved draft.
async fn research_queue<Req, Fut>(app: &mut App, submit: Req, run: QueueRun)
where
    Req: FnOnce(CommandRequest) -> Fut,
    Fut: std::future::Future<Output = CommandCall>,
{
    let kind = match run {
        QueueRun::Bootstrap => AddTasksKind::AddTasksBootstrap,
    };
    match crate::driver::submit(
        submit,
        command_request::Action::AddTasks(AddTasks {
            request: run.request().to_string(),
            kind: kind as i32,
        }),
        "add failed",
    )
    .await
    {
        Ok(()) => {
            app.status = None;
            app.focus = FrameFocus::Output;
        }
        Err(error) => app.status = Some(error),
    }
}

/// What one input left the event loop to do (D1.1).
enum Flow {
    /// Keep looping.
    Continue,
    /// The loop returns this outcome: the shell leaves, the engine keeps
    /// running.
    Detach(Outcome),
    /// A shutdown was requested; the loop stores this pair and its
    /// `next_shutdown` branch polls it. The stream is boxed to keep the enum
    /// small.
    Pending(
        shutdown_request::Scope,
        Box<Streaming<patok_proto::ShutdownUpdate>>,
    ),
    /// The restart command: it needs the terminal, the update stream, the
    /// spawner and the key stream, so the loop performs it.
    Restart,
}

/// Turns one terminal event into an action and runs the one shared dispatch
/// (D1.1): the single input path both the key and the mouse events of
/// [`event_loop`] go through, so no action can be dropped by one input path.
/// Pastes, focus changes and resizes change the app state directly and
/// dispatch no action.
async fn handle_input<R: EngineRpc>(
    app: &mut App,
    event: TermEvent,
    shell_settings: &mut ShellSettings,
    rpc: &mut R,
) -> anyhow::Result<Flow> {
    let action = match event {
        TermEvent::Key(key) => app.on_key(key),
        TermEvent::Mouse(mouse) => app.on_mouse(mouse),
        TermEvent::Paste(text) => {
            app.on_paste(&text);
            Action::None
        }
        TermEvent::FocusGained | TermEvent::FocusLost | TermEvent::Resize(_, _) => Action::None,
    };
    dispatch_action(app, action, shell_settings, rpc).await
}

/// The one action dispatch (D1.1): every `Action` variant has its own arm --
/// no wildcard arm and no catch-all binding, and the deny attribute makes
/// clippy enforce it -- so no input path can silently drop an action. Both
/// the key and the mouse events reach it through [`handle_input`]; the arms
/// are the flows the event loop's two hand-written matches used to run.
#[deny(clippy::wildcard_enum_match_arm)]
async fn dispatch_action<R: EngineRpc>(
    app: &mut App,
    action: Action,
    shell_settings: &mut ShellSettings,
    rpc: &mut R,
) -> anyhow::Result<Flow> {
    match action {
        Action::None => Ok(Flow::Continue),
        Action::StartBuild => {
            start_build(rpc, app).await;
            Ok(Flow::Continue)
        }
        Action::RunDiscovery => {
            run_discovery(rpc, app).await;
            Ok(Flow::Continue)
        }
        // The NeedsQueue bootstrap (T5.5): main-screen Enter, no
        // longer a dialog submit.
        Action::ResearchQueue(run) => {
            research_queue(app, |command| rpc.command(command), run).await;
            Ok(Flow::Continue)
        }
        // Esc while a soft stop is pending: the engine clears the
        // stop, so the loop continues with the next task; the
        // pending SOFT shutdown stream delivers the cancelled
        // Complete update that follows.
        Action::CancelSoftStop => {
            cancel_soft_stop(app, |command| rpc.command(command)).await;
            Ok(Flow::Continue)
        }
        // The submit family (T144.1): the add-task dialog's
        // Enter key -- and every mouse
        // path that runs that key, the primary footer button's
        // click -- go through the one shared dispatch.
        action @ (Action::SubmitTasks(_) | Action::InjectTask(_) | Action::EditTask { .. }) => {
            run_submit_family(app, &action, |command| rpc.command(command)).await;
            Ok(Flow::Continue)
        }
        // The loop performs the restart (T20.6): it reads the key and mouse
        // stream itself while it drains the soft stop, so its detach button
        // works.
        Action::Restart => Ok(Flow::Restart),
        // The shutdown family (T143.1): the `d` key, the first and
        // second `q`, and every mouse path that runs one of those
        // keys -- the m menu's Detach and Quit row clicks -- go
        // through the one shared dispatch.
        action @ (Action::Detach | Action::Quit | Action::Interrupt) => {
            match run_shutdown_family(app, &action, |scope| rpc.request_shutdown(scope)).await? {
                ShutdownFlow::Detach(outcome) => Ok(Flow::Detach(outcome)),
                ShutdownFlow::Pending(scope, stream) => Ok(Flow::Pending(scope, stream)),
                ShutdownFlow::Keep => Ok(Flow::Continue),
            }
        }
        // The overlay closed with nothing left to apply (a clean close
        // or a discard): the drafts are gone from the state already.
        Action::CloseSettings => Ok(Flow::Continue),
        // The close dialog's save choice, its Enter key (T149.1):
        // the one shared dispatch also runs the Save row's
        // click (T146.1). Apply and persist every drafted change
        // through the settings-change flow, one by one; the first
        // rejection stops the loop, keeps the overlay open with
        // the reason and the remaining drafts, and a retry saves
        // only what is left.
        Action::SaveSettings => {
            save_settings(app, shell_settings, rpc).await;
            Ok(Flow::Continue)
        }
        // The theme picker's Enter or click (T43.1): the app state
        // already carries the theme; persist it through the same
        // tui-field path the settings overlay's theme row takes.
        Action::SaveTheme(theme) => {
            save_theme(shell_settings, app, theme);
            Ok(Flow::Continue)
        }
        // S-Tab's run-mode flip (T60.1): the same settings-change
        // flow the overlay's save takes, so the change validates,
        // persists and reports back; the chip follows immediately
        // through `on_settings_applied`, a rejection lands in the
        // status bar.
        Action::SetRunMode(mode) => {
            change_setting(
                app,
                shell_settings,
                Schema::Daemon,
                "run_mode",
                SettingValue::Str(mode),
                rpc,
            )
            .await;
            Ok(Flow::Continue)
        }
        // The model picker opened for a provider with no discovered
        // models (T8.1): the picker stays open and follows the
        // catalog events. A model row's click opens the picker like
        // Enter does, so it can ask for discovery too.
        Action::DiscoverModels(provider) => {
            discover_models(app, &provider, |command| rpc.command(command)).await;
            Ok(Flow::Continue)
        }
        // The task list's delete, move and indent keys (T4.2) -- and
        // every mouse path that runs one of them, the delete dialog's
        // Delete row and its footer's Confirm button (D1.1).
        Action::ChangeTask { id, change } => {
            change_task(app, &id, change, |command| rpc.command(command)).await;
            Ok(Flow::Continue)
        }
        // The Profile row's switch (T8.3): the engine's profile
        // command, sent at once.
        Action::Profile(action) => {
            change_profile(app, action, |command| rpc.command(command)).await;
            Ok(Flow::Continue)
        }
        // A completed drag selection over the output (T23.1): the
        // copy is out of band -- OSC 52 plus the first available
        // helper tool -- and never touches the engine.
        Action::Copy(text) => {
            crate::clipboard::copy(text);
            Ok(Flow::Continue)
        }
    }
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    client: &mut EngineClient<Channel>,
    mut updates: Streaming<patok_proto::EngineUpdate>,
    spawn: &Spawner,
    project_dir: &std::path::Path,
) -> anyhow::Result<Outcome> {
    let mut keys = EventStream::new();
    let mut tick = tokio::time::interval(TICK);
    // The in-flight shutdown, tagged with the scope it was requested with: a
    // completed shutdown is a stop for both scopes, and the shell ends only
    // when the attach stream ends (the engine's ShutdownNotice).
    let mut shutdown: Option<(
        shutdown_request::Scope,
        Streaming<patok_proto::ShutdownUpdate>,
    )> = None;
    let mut stopped_reason: Option<String> = None;
    // The shell's own tui-schema settings: loaded here,
    // applied and persisted by the shell itself, and reloaded when a config file
    // changes on disk.
    let (mut shell_settings, warnings) = ShellSettings::load(project_dir);
    for warning in warnings {
        app.shell_notice(warning);
    }
    mirror_shell_settings(app, &shell_settings);
    let mut ticks: u32 = 0;
    // Set in the shutdown arm when the stream completes (either scope: a SOFT
    // stop or a NOW interrupt): the stream is dropped after the `select!`
    // (its pinned future still borrows `shutdown`), so `next_shutdown` pends
    // again and the shell keeps serving keys.
    let mut shutdown_done;
    // The open terminal's PTY events: handed over from the app each pass,
    // because `select!` cannot borrow the receiver from it.
    let mut pty: Option<tokio::sync::mpsc::Receiver<PtyEvent>> = None;
    let mut pty_done;

    loop {
        if let Some(rx) = app.take_terminal_events() {
            pty = Some(rx);
        }
        // Refit the PTY to the screen before drawing; a crossterm `Resize`
        // wakes the loop through the `Some(Ok(_))` arm, so the next pass
        // lands here.
        let size = terminal.size()?;
        app.fit_terminal(Rect::new(0, 0, size.width, size.height));
        // The timer recomputes on every render: refresh the clock first.
        app.clock.now.set(Instant::now());
        // T20.3: the async writers below (the update and shutdown-progress
        // arms) assign `status` directly, outside every input dispatch; a
        // focused message frame whose message they cleared returns the focus
        // here, before the draw.
        app.settle_focus();
        terminal.draw(|frame| ui::render(frame, app))?;
        shutdown_done = false;
        pty_done = false;
        tokio::select! {
            _ = tick.tick() => {
                ticks = ticks.wrapping_add(1);
                if ticks.is_multiple_of(CONFIG_FILE_POLL_TICKS)
                    && let Some(warnings) = shell_settings.reload_if_changed()
                {
                    for warning in warnings {
                        app.shell_notice(warning);
                    }
                    mirror_shell_settings(app, &shell_settings);
                }
            }
            event = keys.next() => match event {
                Some(Err(e)) => return Err(e.into()),
                None => return Ok(Outcome::Detached { completed: app.run.completed }),
                // Every input -- key, mouse, paste, focus, resize -- goes
                // through the one shared dispatch (D1.1), so no action can
                // be dropped by one input path.
                Some(Ok(event)) => {
                    match handle_input(app, event, &mut shell_settings, &mut *client).await? {
                        Flow::Continue => {}
                        Flow::Detach(outcome) => return Ok(outcome),
                        Flow::Pending(scope, stream) => shutdown = Some((scope, *stream)),
                        Flow::Restart => {
                            // T20.6: the restart reads the key and mouse stream
                            // itself while it drains the soft stop, so its detach
                            // button works; a detach leaves the shell here.
                            if restart_with_input(terminal, app, client, &mut updates, spawn, &mut keys)
                                .await?
                            {
                                return Ok(Outcome::Detached {
                                    completed: app.run.completed,
                                });
                            }
                            // The restart replaced the app; give it the shell's settings.
                            mirror_shell_settings(app, &shell_settings);
                            stopped_reason = None;
                        }
                    }
                }
            },
            update = crate::driver::next_update(&mut updates) => match update {
                Update::Event(event) => {
                    // Entering the idle phase rescans the project, so the
                    // scenario reflects the files as they are now
                    // .
                    let was_idle = app.is_idle();
                    app.apply(event);
                    if !was_idle && app.is_idle() {
                        let dir = std::path::PathBuf::from(app.project.clone());
                        app.project_status = probe_status(&dir).await;
                    }
                }
                Update::UnreadableEvent { kind, error } => {
                    app.status = Some(format!("unreadable {kind} event: {error}"))
                }
                Update::ShutdownNotice(reason) => {
                    app.status = Some(format!("Engine stopping: {reason}"));
                    stopped_reason = Some(reason);
                }
                Update::Ignored => {}
                // The stream ends once the engine is gone.
                Update::StreamEnded => {
                    let reason =
                        stopped_reason.unwrap_or_else(|| "connection to the engine closed".into());
                    return Ok(Outcome::EngineStopped { reason, completed: app.run.completed });
                }
                Update::ConnectionLost(message) => {
                    return Err(anyhow!("lost the engine connection: {message}"))
                }
            },
            progress = next_shutdown(&mut shutdown) => match progress {
                Some(Ok(update)) => {
                    let scope = shutdown.as_ref().expect("a pending shutdown").0;
                    shutdown_progress(app, scope, &update);
                    // A completed shutdown is a stop, not a quit: drop the
                    // finished stream below so keys work again. The shell
                    // still ends through the attach stream when the engine
                    // really exits.
                    if update.phase == shutdown_update::Phase::Complete as i32 {
                        shutdown_done = true;
                    }
                }
                // Stream ended or failed: the engine is gone either way.
                _ => return Ok(Outcome::EngineStopped { reason: "stopped".into(), completed: app.run.completed }),
            },
            event = next_pty(&mut pty) => match event {
                // The loop redraws on its next pass.
                Some(PtyEvent::Output) => {}
                Some(PtyEvent::Exited(status)) => app.on_terminal_exited(status.exit_code()),
                // Both senders are gone: stop polling until the next
                // terminal opens.
                None => pty_done = true,
            },
        }
        if shutdown_done {
            shutdown = None;
        }
        if pty_done {
            pty = None;
        }
    }
}

/// Applies one shutdown-progress update. A completed shutdown is a stop for
/// both scopes, not a quit: the shell keeps running and keys work again. The
/// shell ends only when the attach stream ends -- the ShutdownNotice the
/// engine sends when it really exits (a NOW stop requested while idle, a
/// signal, or the idle timeout), or a lost connection, handled by the caller.
pub fn shutdown_progress(
    app: &mut App,
    scope: shutdown_request::Scope,
    update: &patok_proto::ShutdownUpdate,
) {
    // While a SOFT stop is pending, the two-keys message stays on screen for
    // the whole pending window; the engine's generic progress text does not
    // overwrite it. The Complete update still carries its own message.
    //
    // Each progress update re-assigns the text on purpose, and that stays
    // correct now that the message frame's [x] button hides a message by
    // clearing it (T20.2): every assignment counts as a next message, so it
    // shows the frame again even after [x] hid it. The engine sends these
    // updates only right when the stop starts -- the Started and, for a busy
    // soft stop, the single InProgress update (patok-engine/src/server.rs
    // `shutdown`) -- so a re-show is a genuine fresh report, not a stream of
    // repeats fighting the button.
    if scope == shutdown_request::Scope::Soft
        && update.phase != shutdown_update::Phase::Complete as i32
    {
        app.status = Some(crate::app::SOFT_STOP_PENDING.to_string());
    } else {
        app.status = Some(update.message.clone());
    }
    if update.phase == shutdown_update::Phase::Complete as i32 {
        // The loop has wound down; the engine is idle and keeps serving, so
        // the shell stays open (a SOFT stop finishes the running task first,
        // a NOW interrupt cancels it).
        app.run.stopping = false;
        // R20.9: no soft stop is pending anymore.
        app.run.soft_stop_pending = false;
        // T20.6: the state's buttons are over with the state.
        app.run.stop_buttons = None;
        // D22.1: the shell's own shutdown stream is done, so a later
        // `SoftStopChanged` clears the message like any other shell's.
        app.run.own_shutdown_stream = false;
    }
}

/// Pending forever when no shutdown is in progress.
async fn next_shutdown(
    shutdown: &mut Option<(
        shutdown_request::Scope,
        Streaming<patok_proto::ShutdownUpdate>,
    )>,
) -> Option<Result<patok_proto::ShutdownUpdate, tonic::Status>> {
    match shutdown {
        Some((_, stream)) => stream.message().await.transpose(),
        None => std::future::pending().await,
    }
}

/// Pending forever when no terminal is open.
async fn next_pty(pty: &mut Option<tokio::sync::mpsc::Receiver<PtyEvent>>) -> Option<PtyEvent> {
    match pty {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn start_build<R: EngineRpc>(rpc: &mut R, app: &mut App) {
    app.status = crate::driver::submit(
        |command| rpc.command(command),
        command_request::Action::StartBuild(StartBuild {
            sprint: false,
            profile: None,
        }),
        "start failed",
    )
    .await
    .err();
}

/// Starts one discovery round now (the Enter key while the engine is idle): the round
/// runs in the background, and its output and outcome reach the shell through the
/// attach stream; only a rejection (e.g. a run that just started) lands in the
/// status bar.
async fn run_discovery<R: EngineRpc>(rpc: &mut R, app: &mut App) {
    app.status = crate::driver::submit(
        |command| rpc.command(command),
        command_request::Action::RunDiscovery(RunDiscovery {}),
        "discovery failed",
    )
    .await
    .err();
}

/// Cancels a pending soft stop (Esc while one is pending), generic over the
/// submit RPC like [`change_task`] so tests pass fakes. The app state was
/// already cleared optimistically by the key handler; a rejection (no soft
/// stop pending, e.g. a NOW stop or restart in flight) or a transport failure
/// puts the stop flag and an error message back, and the button-bar buttons
/// follow the stop that is really pending (R20.9): a soft stop the cancel did
/// not end keeps its buttons, an in-flight NOW stop gets none -- the stop is
/// still in flight and its stream finishes the cleanup. On success the
/// pending flag clears: the stop is really cancelled.
async fn cancel_soft_stop<Req, Fut>(app: &mut App, submit: Req)
where
    Req: FnOnce(CommandRequest) -> Fut,
    Fut: std::future::Future<Output = CommandCall>,
{
    match crate::driver::submit(
        submit,
        command_request::Action::CancelSoftStop(CancelSoftStop {}),
        "cancel failed",
    )
    .await
    {
        Ok(()) => app.run.soft_stop_pending = false,
        Err(error) => {
            app.run.stopping = true;
            // R20.9: the buttons follow the real pending stop, not the key
            // handler's optimistic clear.
            app.run.stop_buttons = app.run.soft_stop_pending.then_some(StopButtons::SoftStop);
            app.status = Some(error);
        }
    }
}

/// Persists the theme picker's choice (T43.1): the same path the settings
/// overlay's theme row takes -- validated exactly as an on-disk field, written
/// to the user-local `config.local.toml`, re-merged -- with no engine round trip,
/// since the theme is a
/// tui-schema field. A failed write restores the theme the picker opened with,
/// so the shell matches the file that is still on disk.
pub fn save_theme(shell_settings: &mut ShellSettings, app: &mut App, theme: ThemeKey) {
    match shell_settings.apply("theme", SettingValue::Str(theme.as_str().into())) {
        Ok(warnings) => {
            for warning in warnings {
                app.shell_notice(warning);
            }
            mirror_shell_settings(app, shell_settings);
            app.on_theme_saved();
        }
        Err(error) => app.on_theme_save_failed(error),
    }
}

/// The engine RPCs the shared dispatch asks for (D1.1): one method per call
/// instead of a concrete `EngineClient`, so tests pass fakes. The returned
/// futures borrow the caller, so one flow can run several RPCs in sequence.
trait EngineRpc {
    /// Sends one command and reports its call result.
    fn command(
        &mut self,
        request: CommandRequest,
    ) -> impl std::future::Future<Output = CommandCall>;
    /// Asks for a shutdown of `scope` and reports its call result.
    fn request_shutdown(
        &mut self,
        scope: shutdown_request::Scope,
    ) -> impl std::future::Future<Output = ShutdownCall>;
}

impl EngineRpc for EngineClient<Channel> {
    async fn command(&mut self, request: CommandRequest) -> CommandCall {
        self.submit_command(request).await
    }

    async fn request_shutdown(&mut self, scope: shutdown_request::Scope) -> ShutdownCall {
        self.shutdown(ShutdownRequest {
            scope: scope as i32,
        })
        .await
    }
}

/// Applies and persists one drafted change: a
/// daemon-schema field goes through the engine's settings-change flow, a tui-schema
/// field is applied by the shell itself with no round trip. Returns whether the
/// change applied; the overlay learns the outcome either way -- accepted or rejected
/// with the reason. The submit RPC goes through [`EngineRpc`] instead of a
/// concrete `EngineClient`, so tests pass fakes.
async fn change_setting<R: EngineRpc>(
    app: &mut App,
    shell_settings: &mut ShellSettings,
    schema: Schema,
    field: &str,
    value: patok_config::SettingValue,
    submitter: &mut R,
) -> bool {
    match schema {
        Schema::Daemon => {
            let change = match to_proto(field, value.clone()) {
                Ok(change) => change,
                Err(error) => {
                    app.on_settings_rejected(error);
                    return false;
                }
            };
            match crate::driver::submit(
                |request| submitter.command(request),
                command_request::Action::SettingsChange(SettingsChange {
                    change: Some(change),
                }),
                "settings change failed",
            )
            .await
            {
                Ok(()) => {
                    app.on_settings_applied(schema, field, value);
                    true
                }
                Err(error) => {
                    app.on_settings_rejected(error);
                    false
                }
            }
        }
        Schema::Tui => match shell_settings.apply(field, value.clone()) {
            Ok(warnings) => {
                for warning in warnings {
                    app.shell_notice(warning);
                }
                mirror_shell_settings(app, shell_settings);
                app.on_settings_applied(schema, field, value);
                true
            }
            Err(error) => {
                app.on_settings_rejected(error);
                false
            }
        },
    }
}

/// Runs the close dialog's save choice (T149.1): the one dispatch
/// [`dispatch_action`] routes `SaveSettings` through, so a click on the Save
/// row runs exactly its Enter key's flow. Every
/// drafted change is applied and persisted one by one through the
/// settings-change flow; the first rejection stops the loop and keeps the
/// overlay open with the reason and the remaining drafts, and the overlay
/// closes only once nothing dirty remains. The submit RPC goes through
/// [`EngineRpc`] instead of a concrete `EngineClient`, so tests pass
/// fakes.
async fn save_settings<R: EngineRpc>(
    app: &mut App,
    shell_settings: &mut ShellSettings,
    submitter: &mut R,
) {
    let pending = app.overlay.pending();
    for (schema, field, value) in pending {
        if !change_setting(app, shell_settings, schema, &field, value, submitter).await {
            break;
        }
    }
    if !app.overlay.dirty() {
        app.close_settings();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::interactive::PtyEvent;

    #[tokio::test]
    async fn next_pty_pends_without_a_terminal_and_yields_events_with_one() {
        let mut none = None;
        let pending = tokio::time::timeout(Duration::from_millis(50), super::next_pty(&mut none));
        assert!(pending.await.is_err(), "no terminal pends forever");

        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let mut pty = Some(rx);
        tx.send(PtyEvent::Output).await.unwrap();
        assert!(matches!(
            super::next_pty(&mut pty).await,
            Some(PtyEvent::Output)
        ));
        drop(tx);
        assert!(super::next_pty(&mut pty).await.is_none());
    }

    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use crossterm::event::{
        Event as TermEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    };
    use patok_config::{ConfigFiles, SettingValue, Theme as ThemeKey};
    use patok_core::event::{EngineEvent, Phase, Snapshot};
    use patok_core::pipeline::PipelineState;
    use patok_core::task;
    use patok_core::update::UpdateChannel;
    use patok_proto::{
        AddTasksKind, CommandRequest, CommandResponse, RemoveTask, SettingsChange, command_request,
        settings_change::Change,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;

    use crate::hit::footer_button_rects;
    use crate::overlay::StatusLevel;
    use crate::settings::ShellSettings;
    use crate::ui;

    use super::{
        Action, App, CommandCall, EngineRpc, Flow, FrameFocus, Outcome, QueueRun, Schema,
        ShutdownCall, ShutdownFlow, StopButtons, SubmitFlow, cancel_soft_stop, change_profile,
        change_task, discover_models, handle_input, interrupt_status, research_queue,
        run_shutdown_family, run_submit_family, save_settings, shutdown_accepted,
        shutdown_progress,
    };
    use super::{ModifyOtherKeys, shutdown_request};
    use crate::app::TaskChange;
    use patok_core::settings::ProfileAction;

    fn ansi(command: &ModifyOtherKeys) -> String {
        let mut bytes = String::new();
        crossterm::Command::write_ansi(command, &mut bytes).unwrap();
        bytes
    }

    #[test]
    fn modify_other_keys_sets_and_resets_the_mode() {
        assert_eq!(ansi(&ModifyOtherKeys(2)), "\x1b[>4;2m");
        assert_eq!(ansi(&ModifyOtherKeys(0)), "\x1b[>4m");
    }

    /// An idle shell, the state a fresh attach builds.
    fn app() -> App {
        App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: task::parse("## Group 1\n- [ ] T1.1: scaffold the workspace\n"),
                current_task: None,
                planning: false,
                discovering: false,
                provider: "claude".into(),
                model: String::new(),
                settings: BTreeMap::new(),
                overrides: Default::default(),
                profiles: vec![],
                profile: None,
                pipeline: PipelineState::today(),
                model_catalog: Vec::new(),
                soft_stop_pending: false,
                recent: vec![],
            },
            "0.1.0".into(),
        )
    }

    /// A running engine, so `is_idle` is false and the interrupt status is the
    /// keep-running notice.
    fn running() -> App {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app
    }

    /// A shutdown-request fake that always fails: it records the scope it was
    /// asked for and answers with the given status. tonic's `Streaming` has no
    /// public constructor, so only the failure paths are unit-testable here;
    /// the Ok paths are the shared dispatch's moved code plus the e2e protocol
    /// tests.
    fn failing_request(
        scopes: &Arc<Mutex<Vec<shutdown_request::Scope>>>,
        message: &'static str,
    ) -> impl FnOnce(shutdown_request::Scope) -> std::future::Ready<ShutdownCall> {
        let scopes = Arc::clone(scopes);
        move |scope| {
            scopes.lock().unwrap().push(scope);
            let answer: ShutdownCall = Err(tonic::Status::unavailable(message));
            std::future::ready(answer)
        }
    }

    /// A shutdown-request fake that is never supposed to run: it panics, so
    /// any call fails the test.
    fn unused_request() -> impl FnOnce(shutdown_request::Scope) -> std::future::Pending<ShutdownCall>
    {
        move |scope| panic!("no shutdown request was expected, got {scope:?}")
    }

    /// A submit fake that records the command it was asked for and answers
    /// with the given outcome: an accepting response when `accepted`, a
    /// rejected one carrying `error` otherwise -- so the dispatch's accept
    /// and rejection paths are unit-testable here (the transport failures
    /// take [`failing_submit`]).
    fn recording_submit(
        commands: &Arc<Mutex<Vec<CommandRequest>>>,
        accepted: bool,
        error: &'static str,
    ) -> impl FnOnce(CommandRequest) -> std::future::Ready<CommandCall> {
        let commands = Arc::clone(commands);
        move |command| {
            commands.lock().unwrap().push(command);
            std::future::ready(Ok(tonic::Response::new(CommandResponse {
                accepted,
                error: error.into(),
                ..Default::default()
            })))
        }
    }

    /// A submit fake that always fails with the given status.
    fn failing_submit(
        message: &'static str,
    ) -> impl FnOnce(CommandRequest) -> std::future::Ready<CommandCall> {
        move |_command| {
            let answer: CommandCall = Err(tonic::Status::unavailable(message));
            std::future::ready(answer)
        }
    }

    /// A submit fake that is never supposed to run: it panics, so any call
    /// fails the test.
    fn unused_submit() -> impl FnOnce(CommandRequest) -> std::future::Pending<CommandCall> {
        move |command| panic!("no submit was expected, got {command:?}")
    }

    /// A shell settings holder whose user-local layer is a tempdir file (the
    /// settings.rs `holder` pattern), so tui drafts persist somewhere real.
    fn shell() -> (tempfile::TempDir, ShellSettings) {
        let dir = tempfile::tempdir().unwrap();
        let (settings, warnings) = ShellSettings::with_files(
            ConfigFiles {
                user_global: Some(dir.path().join("config.toml")),
                user_local: Some(dir.path().join("config.local.toml")),
            },
            dir.path(),
            None,
        );
        assert!(warnings.is_empty());
        (dir, settings)
    }

    /// A save-flow submit fake: it records the command it was asked for into
    /// the shared list and answers with the given outcome -- the same
    /// recording-and-answer shape as [`recording_submit`], on the
    /// [`EngineRpc`] trait the shared dispatch takes.
    struct RecordingSave {
        commands: Arc<Mutex<Vec<CommandRequest>>>,
        accepted: bool,
        error: &'static str,
    }

    impl EngineRpc for RecordingSave {
        async fn command(&mut self, request: CommandRequest) -> CommandCall {
            self.commands.lock().unwrap().push(request);
            Ok(tonic::Response::new(CommandResponse {
                accepted: self.accepted,
                error: self.error.into(),
                ..Default::default()
            }))
        }

        async fn request_shutdown(&mut self, scope: shutdown_request::Scope) -> ShutdownCall {
            panic!("no shutdown request was expected, got {scope:?}")
        }
    }

    /// A save-flow submit fake that is never supposed to run: its RPCs panic,
    /// so any call fails the test.
    struct UnusedSave;

    impl EngineRpc for UnusedSave {
        async fn command(&mut self, request: CommandRequest) -> CommandCall {
            panic!("no submit was expected, got {request:?}")
        }

        async fn request_shutdown(&mut self, scope: shutdown_request::Scope) -> ShutdownCall {
            panic!("no shutdown request was expected, got {scope:?}")
        }
    }

    /// The app at the save dispatch: the dialog gone (its Save choice, key
    /// or click, already dismissed it), the overlay open with the drafted
    /// changes pending.
    fn save_app(drafts: &[(&str, &str)]) -> App {
        let mut app = app();
        app.open_settings();
        for (field, value) in drafts {
            app.overlay
                .drafts
                .insert((*field).into(), SettingValue::Str((*value).into()));
        }
        app
    }

    /// The app at the close dialog's Save row (T146.1): the dialog open, row
    /// 0 (Save) selected, the choice rows' area recorded. The body rect lies
    /// outside any other recorded rect, so its rows 0-2 are the choices.
    fn confirm_app() -> (App, Rect) {
        let mut app = save_app(&[("builder_model", "opus")]);
        // The real flow opens the dialog: Esc on the dirty overlay.
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Action::None
        );
        assert_eq!(app.overlay.confirm_selected, 0);
        let body = Rect::new(0, 20, 50, 6);
        app.overlay.confirm_body.set(body);
        (app, body)
    }

    /// A mouse event of `kind` at (`column`, `row`).
    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Detach maps to the detached outcome with the completed count, and no
    /// shutdown request is sent -- the engine keeps running.
    #[tokio::test]
    async fn detach_maps_to_the_detached_outcome_without_a_request() {
        let mut app = app();
        app.run.completed = 3;
        let flow = run_shutdown_family(&mut app, &Action::Detach, unused_request())
            .await
            .unwrap();
        assert!(matches!(
            flow,
            ShutdownFlow::Detach(Outcome::Detached { completed: 3 })
        ));
    }

    /// Quit asks for a SOFT stop, leaves the app state's status alone, and
    /// propagates a transport failure with the `q` key's message.
    #[tokio::test]
    async fn quit_requests_a_soft_stop_and_propagates_a_failure() {
        let mut app = app();
        let scopes = Arc::new(Mutex::new(Vec::new()));
        let error = run_shutdown_family(
            &mut app,
            &Action::Quit,
            failing_request(&scopes, "unavailable"),
        )
        .await
        .err()
        .expect("quit propagates a failed shutdown request");
        assert_eq!(error.to_string(), "could not request engine shutdown");
        assert_eq!(*scopes.lock().unwrap(), vec![shutdown_request::Scope::Soft]);
        assert_eq!(app.status, None);
    }

    /// Interrupt asks for a NOW stop and tolerates an engine that is already
    /// exiting: the failure lands in the status bar and the loop keeps going,
    /// polling the earlier shutdown's stream.
    #[tokio::test]
    async fn interrupt_requests_a_now_stop_and_tolerates_an_exiting_engine() {
        let mut app = app();
        let scopes = Arc::new(Mutex::new(Vec::new()));
        let flow = run_shutdown_family(
            &mut app,
            &Action::Interrupt,
            failing_request(&scopes, "the engine is exiting"),
        )
        .await
        .unwrap();
        assert!(matches!(flow, ShutdownFlow::Keep));
        assert_eq!(*scopes.lock().unwrap(), vec![shutdown_request::Scope::Now]);
        assert_eq!(
            app.status.as_deref(),
            Some("interrupt failed: the engine is exiting")
        );
        // R20.9: no soft stop was ever accepted, so no soft-stop buttons show.
        assert_eq!(app.run.stop_buttons, None);
    }

    /// The interrupt status line is the true quit's stopping message while
    /// idle and the keep-running notice otherwise -- the shared dispatch's
    /// exact texts.
    #[test]
    fn interrupt_status_names_the_true_quit_while_idle() {
        assert_eq!(interrupt_status(&app()), "Stopping the engine...");
        assert_eq!(
            interrupt_status(&running()),
            "Interrupting -- the current task is cancelled and the app keeps running."
        );
    }

    /// A plain character key press, as `on_key` receives it.
    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// R20.9: Esc during an in-flight NOW interrupt is rejected (no soft stop
    /// is pending), and the failed cancel must not bring the soft-stop buttons
    /// back -- the accepted NOW stop replaced the soft stop.
    #[tokio::test]
    async fn esc_during_a_now_interrupt_leaves_no_soft_stop_buttons() {
        let mut app = running();
        // The first q soft-stops; the engine accepts it.
        assert_eq!(app.on_key(key('q')), Action::Quit);
        shutdown_accepted(&mut app, shutdown_request::Scope::Soft);
        assert!(app.run.soft_stop_pending);
        // The second q interrupts; the engine accepts the NOW stop, which
        // replaces the pending soft stop.
        assert_eq!(app.on_key(key('q')), Action::Interrupt);
        shutdown_accepted(&mut app, shutdown_request::Scope::Now);
        assert!(!app.run.soft_stop_pending);
        // Esc asks to cancel; the engine rejects it -- a NOW stop is in
        // flight, no soft stop is pending.
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Action::CancelSoftStop
        );
        let commands = Arc::new(Mutex::new(Vec::new()));
        cancel_soft_stop(
            &mut app,
            recording_submit(&commands, false, "no soft stop is pending"),
        )
        .await;
        assert_eq!(
            commands.lock().unwrap().as_slice(),
            &[CommandRequest {
                action: Some(command_request::Action::CancelSoftStop(
                    patok_proto::CancelSoftStop {}
                )),
            }]
        );
        // The stop is still in flight, but it is the NOW stop: no buttons.
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, None);
        assert_eq!(app.status.as_deref(), Some("no soft stop is pending"));
    }

    /// R20.9: a failed interrupt during a pending soft stop leaves that stop
    /// with its buttons -- the NOW request never replaced the soft stop.
    #[tokio::test]
    async fn a_failed_interrupt_keeps_the_pending_soft_stops_buttons() {
        let mut app = running();
        assert_eq!(app.on_key(key('q')), Action::Quit);
        shutdown_accepted(&mut app, shutdown_request::Scope::Soft);
        // The second q asks for a NOW interrupt; the key handler cleared the
        // buttons optimistically, and the request fails.
        assert_eq!(app.on_key(key('q')), Action::Interrupt);
        assert_eq!(app.run.stop_buttons, None);
        let scopes = Arc::new(Mutex::new(Vec::new()));
        let flow = run_shutdown_family(
            &mut app,
            &Action::Interrupt,
            failing_request(&scopes, "the engine is exiting"),
        )
        .await
        .unwrap();
        assert!(matches!(flow, ShutdownFlow::Keep));
        assert_eq!(*scopes.lock().unwrap(), vec![shutdown_request::Scope::Now]);
        // The soft stop is still the real pending stop, so its buttons return.
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
        assert_eq!(
            app.status.as_deref(),
            Some("interrupt failed: the engine is exiting")
        );
    }

    /// R20.9: a failed cancel of a real pending soft stop puts the stop flag
    /// and the soft-stop buttons back.
    #[tokio::test]
    async fn a_failed_cancel_restores_the_real_pending_stops_buttons() {
        let mut app = running();
        assert_eq!(app.on_key(key('q')), Action::Quit);
        shutdown_accepted(&mut app, shutdown_request::Scope::Soft);
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Action::CancelSoftStop
        );
        // The key handler cleared the state optimistically; the cancel fails.
        assert!(!app.run.stopping);
        cancel_soft_stop(&mut app, failing_submit("gone")).await;
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .starts_with("cancel failed: ")
        );
    }

    /// R20.9: a successful cancel clears the pending flag -- the soft stop is
    /// really cancelled.
    #[tokio::test]
    async fn a_successful_cancel_clears_the_pending_flag() {
        let mut app = running();
        assert_eq!(app.on_key(key('q')), Action::Quit);
        shutdown_accepted(&mut app, shutdown_request::Scope::Soft);
        assert!(app.run.soft_stop_pending);
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Action::CancelSoftStop
        );
        let commands = Arc::new(Mutex::new(Vec::new()));
        cancel_soft_stop(&mut app, recording_submit(&commands, true, "")).await;
        assert_eq!(commands.lock().unwrap().len(), 1);
        assert!(!app.run.soft_stop_pending);
        assert!(!app.run.stopping);
        assert_eq!(app.run.stop_buttons, None);
    }

    /// R20.9: a Complete update through `shutdown_progress` clears the pending
    /// flag -- the soft stop finished.
    #[test]
    fn a_completed_shutdown_clears_the_pending_flag() {
        use patok_proto::{ShutdownUpdate, shutdown_update};

        let mut app = running();
        assert_eq!(app.on_key(key('q')), Action::Quit);
        shutdown_accepted(&mut app, shutdown_request::Scope::Soft);
        assert!(app.run.soft_stop_pending);
        let update = ShutdownUpdate {
            phase: shutdown_update::Phase::Complete as i32,
            message: "Soft stop complete.".into(),
        };
        shutdown_progress(&mut app, shutdown_request::Scope::Soft, &update);
        assert!(!app.run.soft_stop_pending);
        assert!(!app.run.stopping);
        assert_eq!(app.run.stop_buttons, None);
    }

    /// D22.1: after `q`, `q` with both scopes accepted, the shell is in its
    /// own NOW interrupt; late soft-stop events must not alter that state.
    #[test]
    fn late_soft_stop_events_do_not_touch_an_own_now_interrupt() {
        let mut app = running();
        assert_eq!(app.on_key(key('q')), Action::Quit);
        shutdown_accepted(&mut app, shutdown_request::Scope::Soft);
        assert_eq!(app.on_key(key('q')), Action::Interrupt);
        shutdown_accepted(&mut app, shutdown_request::Scope::Now);
        assert!(app.run.stopping);
        assert!(!app.run.soft_stop_pending);
        assert!(app.run.own_shutdown_stream);

        let status = app.status.clone();
        app.apply(EngineEvent::SoftStopChanged { pending: true });
        app.apply(EngineEvent::SoftStopChanged { pending: false });
        assert!(app.run.stopping);
        assert!(!app.run.soft_stop_pending);
        assert_eq!(app.run.stop_buttons, None);
        assert_eq!(app.status, status);
    }

    /// D22.1: a soft-stop end event clears the flags but keeps the message
    /// while this shell's own shutdown stream is still on its way; the
    /// stream's Complete update replaces the message.
    #[test]
    fn a_soft_stop_end_event_keeps_the_message_until_the_own_stream_completes() {
        use patok_proto::{ShutdownUpdate, shutdown_update};

        let mut app = running();
        assert_eq!(app.on_key(key('q')), Action::Quit);
        shutdown_accepted(&mut app, shutdown_request::Scope::Soft);
        assert!(app.run.own_shutdown_stream);

        // The engine ended the stop (another shell cancelled it, or the
        // running task finished): the flags clear, but the message stays --
        // a focused message frame must not lose focus before the shell's own
        // Complete update arrives.
        app.apply(EngineEvent::SoftStopChanged { pending: false });
        assert!(!app.run.stopping);
        assert!(!app.run.soft_stop_pending);
        assert_eq!(app.run.stop_buttons, None);
        assert_eq!(app.status.as_deref(), Some(crate::app::SOFT_STOP_PENDING));

        let update = ShutdownUpdate {
            phase: shutdown_update::Phase::Complete as i32,
            message: "Soft stop cancelled -- the build keeps running.".into(),
        };
        shutdown_progress(&mut app, shutdown_request::Scope::Soft, &update);
        assert_eq!(
            app.status.as_deref(),
            Some("Soft stop cancelled -- the build keeps running.")
        );
        assert!(!app.run.own_shutdown_stream);
    }

    /// D22.1: an idle quit and a restart state drive themselves, so both
    /// ignore late soft-stop events.
    #[test]
    fn an_idle_quit_and_a_restart_ignore_soft_stop_events() {
        // The idle quit: `q` while idle is the true quit, a NOW stop.
        let mut app = app();
        assert_eq!(app.on_key(key('q')), Action::Interrupt);
        shutdown_accepted(&mut app, shutdown_request::Scope::Now);
        assert!(app.run.stopping);
        assert!(!app.run.soft_stop_pending);
        let status = app.status.clone();
        app.apply(EngineEvent::SoftStopChanged { pending: true });
        app.apply(EngineEvent::SoftStopChanged { pending: false });
        assert!(app.run.stopping);
        assert!(!app.run.soft_stop_pending);
        assert_eq!(app.run.stop_buttons, None);
        assert_eq!(app.status, status);

        // The restart: the `r` key on a version mismatch holds the restart
        // state through its soft-stop phase.
        let mut app = running();
        app.check_version("0.2.0");
        assert_eq!(app.on_key(key('r')), Action::Restart);
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::Restart));
        let status = app.status.clone();
        app.apply(EngineEvent::SoftStopChanged { pending: true });
        app.apply(EngineEvent::SoftStopChanged { pending: false });
        assert!(app.run.stopping);
        assert!(!app.run.soft_stop_pending);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::Restart));
        assert_eq!(app.status, status);
    }

    /// The model picker's discovery request (T8.1) carries the provider slug; a
    /// rejection lands in the status bar and an accepted one leaves it alone.
    #[tokio::test]
    async fn discover_models_sends_the_provider_and_reports_a_rejection() {
        let mut app = app();
        let commands = Arc::new(Mutex::new(Vec::new()));
        discover_models(&mut app, "codex", recording_submit(&commands, true, "")).await;
        {
            let sent = commands.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert!(matches!(
                &sent[0].action,
                Some(patok_proto::command_request::Action::DiscoverModels(d)) if d.provider == "codex"
            ));
        }
        assert_eq!(app.status, None);
        discover_models(
            &mut app,
            "vibe",
            recording_submit(&commands, false, "no discovery"),
        )
        .await;
        assert_eq!(app.status.as_deref(), Some("no discovery"));
    }

    fn four_task_app() -> App {
        let mut app = app();
        app.run.tasks = task::parse("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T2.1: c\n- [ ] T2.2: d\n");
        app.task_cursor = Some(1);
        app
    }

    /// Each task change sends its matching proto command, and an accepted one
    /// moves the cursor onto the task's new row.
    #[tokio::test]
    async fn change_task_sends_the_matching_command_and_follows_the_task() {
        use patok_proto::command_request::Action as Proto;
        use patok_proto::move_task::Direction;
        // Indent of T1.2 has no other-group row above it, so the cursor stays.
        let cases = [
            (TaskChange::Remove, 1),
            (TaskChange::MoveUp, 0),
            (TaskChange::MoveDown, 2),
            (TaskChange::Indent, 1),
            (TaskChange::Outdent, 1),
        ];
        for (change, cursor) in cases {
            let mut app = four_task_app();
            let commands = Arc::new(Mutex::new(Vec::new()));
            change_task(
                &mut app,
                "T1.2",
                change,
                recording_submit(&commands, true, ""),
            )
            .await;
            let sent = commands.lock().unwrap();
            assert_eq!(sent.len(), 1);
            match (change, sent[0].action.as_ref().unwrap()) {
                (TaskChange::Remove, Proto::RemoveTask(r)) => assert_eq!(r.id, "T1.2"),
                (TaskChange::MoveUp, Proto::MoveTask(m)) => {
                    assert_eq!((m.id.as_str(), m.direction), ("T1.2", Direction::Up as i32));
                }
                (TaskChange::MoveDown, Proto::MoveTask(m)) => {
                    assert_eq!(
                        (m.id.as_str(), m.direction),
                        ("T1.2", Direction::Down as i32)
                    );
                }
                (TaskChange::Indent, Proto::IndentTask(i)) => assert_eq!(i.id, "T1.2"),
                (TaskChange::Outdent, Proto::OutdentTask(o)) => assert_eq!(o.id, "T1.2"),
                (change, other) => panic!("{change:?} sent {other:?}"),
            }
            assert_eq!(app.task_cursor, Some(cursor), "{change:?}");
            assert_eq!(app.status, None);
        }
    }

    /// A rejection shows the engine's reason and leaves the cursor; a transport
    /// failure gets the prefix.
    #[tokio::test]
    async fn change_task_reports_a_rejection_and_a_transport_error() {
        let mut app = four_task_app();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let reason = "task T1.2 has no task above it to swap with";
        change_task(
            &mut app,
            "T1.2",
            TaskChange::MoveUp,
            recording_submit(&commands, false, reason),
        )
        .await;
        assert_eq!(app.status.as_deref(), Some(reason));
        assert_eq!(app.task_cursor, Some(1));
        change_task(&mut app, "T1.2", TaskChange::MoveUp, failing_submit("gone")).await;
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .starts_with("task change failed: ")
        );
        assert_eq!(app.task_cursor, Some(1));
    }

    /// An indent the engine refuses as joining a completed group shows as an
    /// error status and leaves the cursor and the task list as they were.
    #[tokio::test]
    async fn change_task_shows_an_indent_refusal_without_changing_the_list() {
        use patok_proto::command_request::Action as Proto;
        let mut app = four_task_app();
        app.task_cursor = Some(2);
        let before = app.run.tasks.clone();
        let reason = "task T2.1 cannot be indented: it, a task it would pass, or the group it would join is completed";
        let commands = Arc::new(Mutex::new(Vec::new()));
        change_task(
            &mut app,
            "T2.1",
            TaskChange::Indent,
            recording_submit(&commands, false, reason),
        )
        .await;
        assert_eq!(app.status.as_deref(), Some(reason));
        assert_eq!(app.task_cursor, Some(2));
        assert_eq!(app.run.tasks, before);
        let sent = commands.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            sent[0].action.as_ref().unwrap(),
            Proto::IndentTask(i) if i.id == "T2.1"
        ));
    }

    /// A profile switch sends the engine's profile command (T8.3); on accept
    /// the overlay status clears and the app's profile follows at once, so a
    /// quick second keypress cycles from the new value instead of waiting for
    /// the engine's `ProfilesChanged` broadcast.
    #[tokio::test]
    async fn change_profile_sends_the_select_command_and_follows_the_profile() {
        use patok_proto::command_request::Action as Proto;
        use patok_proto::profile_command::Action as ProfileProto;
        let mut app = app();
        assert!(app.modals.push(crate::modal::Modal::Overlay));
        app.overlay.status = Some(("stale".into(), StatusLevel::Info));
        let commands = Arc::new(Mutex::new(Vec::new()));
        change_profile(
            &mut app,
            ProfileAction::Select(Some("cheap".into())),
            recording_submit(&commands, true, ""),
        )
        .await;
        let sent = commands.lock().unwrap();
        assert_eq!(sent.len(), 1);
        match sent[0].action.as_ref().unwrap() {
            Proto::Profile(command) => match command.action.as_ref().unwrap() {
                ProfileProto::Select(name) => assert_eq!(name, "cheap"),
                other => panic!("unexpected profile action {other:?}"),
            },
            other => panic!("unexpected command {other:?}"),
        }
        assert_eq!(app.profile.as_deref(), Some("cheap"));
        assert_eq!(app.overlay.status, None);
    }

    /// Selecting `default` is `Select(None)`, which the wire maps to the
    /// proto's empty select; on accept the app's profile clears (T8.3).
    #[tokio::test]
    async fn change_profile_selecting_default_sends_the_empty_select() {
        use patok_proto::command_request::Action as Proto;
        use patok_proto::profile_command::Action as ProfileProto;
        let mut app = app();
        app.profile = Some("cheap".into());
        let commands = Arc::new(Mutex::new(Vec::new()));
        change_profile(
            &mut app,
            ProfileAction::Select(None),
            recording_submit(&commands, true, ""),
        )
        .await;
        let sent = commands.lock().unwrap();
        assert_eq!(sent.len(), 1);
        match sent[0].action.as_ref().unwrap() {
            Proto::Profile(command) => match command.action.as_ref().unwrap() {
                ProfileProto::Select(name) => assert_eq!(name, ""),
                other => panic!("unexpected profile action {other:?}"),
            },
            other => panic!("unexpected command {other:?}"),
        }
        assert_eq!(app.profile, None);
    }

    /// A rejection lands on the overlay's status line (the profile row lives
    /// in the overlay) and leaves the app's profile unchanged; a transport
    /// failure gets the prefix (T8.3).
    #[tokio::test]
    async fn change_profile_reports_a_rejection_on_the_overlay_status_line() {
        let mut app = app();
        assert!(app.modals.push(crate::modal::Modal::Overlay));
        let reason = "profile 'cheap' does not exist";
        let commands = Arc::new(Mutex::new(Vec::new()));
        change_profile(
            &mut app,
            ProfileAction::Select(Some("cheap".into())),
            recording_submit(&commands, false, reason),
        )
        .await;
        assert_eq!(
            app.overlay.status.as_ref().map(|(text, _)| text.as_str()),
            Some(reason)
        );
        assert_eq!(app.profile, None);
        change_profile(
            &mut app,
            ProfileAction::Select(Some("cheap".into())),
            failing_submit("gone"),
        )
        .await;
        assert!(
            app.overlay
                .status
                .as_ref()
                .unwrap()
                .0
                .starts_with("profile change failed: ")
        );
        assert_eq!(app.profile, None);
    }

    /// Every other action keeps its own arm in the shared dispatch: the
    /// shutdown family returns `Keep` for them without a request, so their
    /// own arms in [`dispatch_action`] are unchanged (the submit family goes
    /// through `run_submit_family`).
    #[tokio::test]
    async fn other_actions_keep_looping_without_a_request() {
        for action in [
            Action::None,
            Action::StartBuild,
            Action::SaveTheme(ThemeKey::default()),
        ] {
            let mut app = app();
            let flow = run_shutdown_family(&mut app, &action, unused_request())
                .await
                .unwrap();
            assert!(matches!(flow, ShutdownFlow::Keep), "{action:?}");
            assert_eq!(app.status, None);
        }
    }

    /// The add-task dialog's submit (T144.1) sends the planner-kind AddTasks
    /// command with the typed text, and the driver's accepted-submit cleanup
    /// closes the dialog with the output frame focused.
    #[tokio::test]
    async fn submit_tasks_sends_the_planner_add_tasks_and_closes_on_accept() {
        let mut app = app();
        app.open_dialog();
        app.dialog.editor.set_text("add a login page");
        let commands = Arc::new(Mutex::new(Vec::new()));
        let flow = run_submit_family(
            &mut app,
            &Action::SubmitTasks("add a login page".into()),
            recording_submit(&commands, true, ""),
        )
        .await;
        assert!(matches!(flow, SubmitFlow::Handled));
        let commands = commands.lock().unwrap();
        assert_eq!(commands.len(), 1);
        match &commands[0].action {
            Some(command_request::Action::AddTasks(add)) => {
                assert_eq!(add.request, "add a login page");
                assert_eq!(add.kind, AddTasksKind::AddTasksPlanner as i32);
            }
            other => panic!("expected an AddTasks command, got {other:?}"),
        }
        assert!(!app.dialog_open());
        assert_eq!(app.focus, FrameFocus::Output);
        assert_eq!(app.dialog.editor.text(), "");
    }

    /// Main-screen Enter's NeedsQueue bootstrap (T5.5) sends the bootstrap
    /// kind with its request text, hands the focus to the output frame and
    /// leaves the add dialog's saved draft alone.
    #[tokio::test]
    async fn research_queue_sends_the_bootstrap_kind_and_focuses_the_output() {
        let mut app = app();
        app.open_dialog();
        app.dialog.editor.set_text("a draft");
        app.close_dialog();
        let commands = Arc::new(Mutex::new(Vec::new()));
        research_queue(
            &mut app,
            recording_submit(&commands, true, ""),
            QueueRun::Bootstrap,
        )
        .await;
        let commands = commands.lock().unwrap();
        assert_eq!(commands.len(), 1);
        match &commands[0].action {
            Some(command_request::Action::AddTasks(add)) => {
                assert_eq!(add.request, QueueRun::Bootstrap.request());
                assert_eq!(add.kind, AddTasksKind::AddTasksBootstrap as i32);
            }
            other => panic!("expected an AddTasks command, got {other:?}"),
        }
        assert_eq!(app.focus, FrameFocus::Output);
        assert_eq!(app.dialog.editor.text(), "a draft");
        assert_eq!(app.status, None);
    }

    /// A failed bootstrap reports in the status bar, not in the dialog.
    #[tokio::test]
    async fn a_failed_research_queue_reports_in_the_status_bar() {
        let mut app = app();
        research_queue(&mut app, failing_submit("nope"), QueueRun::Bootstrap).await;
        assert_eq!(app.status.as_deref(), Some("add failed: nope"));
        assert_ne!(app.focus, FrameFocus::Output);
    }

    /// A rejected or failed add keeps the dialog open on the input with its
    /// error -- the same cleanup the Enter key's failure takes.
    #[tokio::test]
    async fn a_failed_add_keeps_the_dialog_open_with_the_error() {
        // The engine rejected the request: its reason lands in the dialog.
        let mut app = app();
        app.open_dialog();
        app.dialog.editor.set_text("add a login page");
        run_submit_family(
            &mut app,
            &Action::SubmitTasks("add a login page".into()),
            recording_submit(&Arc::new(Mutex::new(Vec::new())), false, "planner busy"),
        )
        .await;
        assert!(app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "add a login page");
        assert_eq!(app.dialog.status.as_deref(), Some("planner busy"));

        // The transport failed: the add's failure message lands instead.
        run_submit_family(
            &mut app,
            &Action::SubmitTasks("add a login page".into()),
            failing_submit("nope"),
        )
        .await;
        assert!(app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "add a login page");
        assert_eq!(app.dialog.status.as_deref(), Some("add failed: nope"));
    }

    /// The add dialog's plain add (T5.2) sends the InjectTask command and
    /// closes the dialog with the task list focused on accept; a rejection
    /// or transport failure keeps it open with the error.
    #[tokio::test]
    async fn plain_add_sends_the_inject_command_and_closes_the_dialog_on_accept() {
        let mut accepted = app();
        accepted.open_dialog();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let flow = run_submit_family(
            &mut accepted,
            &Action::InjectTask("- [ ] T78.1: Polish the README".into()),
            recording_submit(&commands, true, ""),
        )
        .await;
        assert!(matches!(flow, SubmitFlow::Handled));
        {
            let commands = commands.lock().unwrap();
            match &commands[0].action {
                Some(command_request::Action::InjectTask(inject)) => {
                    assert_eq!(inject.text, "- [ ] T78.1: Polish the README");
                }
                other => panic!("expected an InjectTask command, got {other:?}"),
            }
        }
        assert!(!accepted.dialog_open());
        assert_eq!(accepted.focus, FrameFocus::Tasks);
        // A rejected append keeps the modal open with the engine's reason.
        let mut rejected = app();
        rejected.open_dialog();
        run_submit_family(
            &mut rejected,
            &Action::InjectTask("- [ ] T78.1: Polish the README".into()),
            recording_submit(&Arc::new(Mutex::new(Vec::new())), false, "empty text"),
        )
        .await;
        assert!(rejected.dialog_open());
        assert_eq!(
            rejected.dialog.status.as_deref(),
            Some("could not append to TASKS.md: empty text")
        );

        // A failed append keeps the modal open with the transport's error.
        run_submit_family(
            &mut rejected,
            &Action::InjectTask("- [ ] T78.1: Polish the README".into()),
            failing_submit("nope"),
        )
        .await;
        assert!(rejected.dialog_open());
        assert_eq!(
            rejected.dialog.status.as_deref(),
            Some("could not append to TASKS.md: inject failed: nope")
        );
    }

    /// The edit dialog's confirm (T4.3) sends the EditTask command and closes
    /// the dialog with the task list focused on accept; a rejection or
    /// transport failure keeps it open with the error.
    #[tokio::test]
    async fn edit_sends_the_edit_command_and_closes_the_dialog_on_accept() {
        let mut accepted = app();
        accepted.run.tasks = patok_core::task::parse("- [ ] T1.2: old\n");
        accepted.focus = FrameFocus::Tasks;
        accepted.edit_selected_task();
        assert!(accepted.dialog_open());
        let action = Action::EditTask {
            id: "T1.2".into(),
            description: "new".into(),
        };
        let commands = Arc::new(Mutex::new(Vec::new()));
        let flow = run_submit_family(
            &mut accepted,
            &action,
            recording_submit(&commands, true, ""),
        )
        .await;
        assert!(matches!(flow, SubmitFlow::Handled));
        {
            let commands = commands.lock().unwrap();
            match &commands[0].action {
                Some(command_request::Action::EditTask(edit)) => {
                    assert_eq!(edit.id, "T1.2");
                    assert_eq!(edit.description, "new");
                }
                other => panic!("expected an EditTask command, got {other:?}"),
            }
        }
        assert!(!accepted.dialog_open());
        assert_eq!(accepted.focus, FrameFocus::Tasks);

        let mut rejected = app();
        rejected.run.tasks = patok_core::task::parse("- [ ] T1.2: old\n");
        rejected.edit_selected_task();
        run_submit_family(
            &mut rejected,
            &action,
            recording_submit(
                &Arc::new(Mutex::new(Vec::new())),
                false,
                "task T1.2 is completed and cannot be edited",
            ),
        )
        .await;
        assert!(rejected.dialog_open());
        assert_eq!(
            rejected.dialog.status.as_deref(),
            Some("could not edit task T1.2: task T1.2 is completed and cannot be edited")
        );
        run_submit_family(&mut rejected, &action, failing_submit("nope")).await;
        assert_eq!(
            rejected.dialog.status.as_deref(),
            Some("could not edit task T1.2: edit failed: nope")
        );
    }

    /// Every other action keeps its own arm in the event loop: the shared
    /// submit dispatch returns `Keep` for them without an RPC, leaving the
    /// app state untouched.
    #[tokio::test]
    async fn non_submit_actions_keep_their_own_arms() {
        for action in [
            Action::None,
            Action::StartBuild,
            Action::Detach,
            Action::Quit,
        ] {
            let mut app = app();
            app.open_dialog();
            let flow = run_submit_family(&mut app, &action, unused_submit()).await;
            assert!(matches!(flow, SubmitFlow::Keep), "{action:?}");
            assert!(app.dialog_open(), "{action:?}");
            assert_eq!(app.dialog.status, None, "{action:?}");
        }
    }

    /// The shared save dispatch (T149.1) applies and persists every drafted
    /// change one by one -- the daemon field through the engine's
    /// settings-change command, the tui field by the shell itself -- and the
    /// overlay closes once nothing dirty remains.
    #[tokio::test]
    async fn save_settings_applies_and_persists_every_draft_and_closes_the_overlay() {
        let (temp, mut shell) = shell();
        let mut app = save_app(&[("builder_model", "opus"), ("update_channel", "dev")]);
        let commands = Arc::new(Mutex::new(Vec::new()));
        let mut submit = RecordingSave {
            commands: Arc::clone(&commands),
            accepted: true,
            error: "",
        };
        save_settings(&mut app, &mut shell, &mut submit).await;
        // The tui field takes no RPC: exactly the one daemon command ran.
        let commands = commands.lock().unwrap();
        assert_eq!(commands.len(), 1);
        match &commands[0].action {
            Some(command_request::Action::SettingsChange(change)) => {
                assert_eq!(
                    change.change,
                    Some(Change::RoleModel(patok_proto::RoleModel {
                        role: 3,
                        model: "opus".into()
                    })),
                    "{change:?}"
                );
            }
            other => panic!("expected a SettingsChange command, got {other:?}"),
        }
        assert!(!app.settings_open());
        assert!(app.overlay.drafts.is_empty());
        assert_eq!(
            app.settings.get("builder_model"),
            Some(&SettingValue::Str("opus".into()))
        );
        assert_eq!(shell.settings().update_channel, UpdateChannel::Dev);
        assert_eq!(app.tui.update_channel, UpdateChannel::Dev);
        let text = std::fs::read_to_string(temp.path().join("config.local.toml")).unwrap();
        assert!(text.contains("update_channel = \"dev\""), "{text}");
    }

    /// A rejected change stops the save loop: the overlay stays open with
    /// the reason and the unspent drafts, and a retry saves only what is
    /// left.
    #[tokio::test]
    async fn a_rejection_keeps_the_overlay_open_and_a_retry_saves_the_rest() {
        let (_temp, mut shell) = shell();
        let mut app = save_app(&[("builder_provider", "vibe"), ("builder_model", "opus")]);
        // `provider` precedes `model` in the pending rows, so the provider
        // draft applies and the model draft takes the rejection.
        let commands = Arc::new(Mutex::new(Vec::new()));
        /// Records every command and rejects anything but a provider change.
        struct RejectingModels {
            commands: Arc<Mutex<Vec<CommandRequest>>>,
        }

        impl EngineRpc for RejectingModels {
            async fn command(&mut self, request: CommandRequest) -> CommandCall {
                let accepted = matches!(
                    request.action,
                    Some(command_request::Action::SettingsChange(SettingsChange {
                        change: Some(Change::RoleProvider(_)),
                    }))
                );
                self.commands.lock().unwrap().push(request);
                Ok(tonic::Response::new(CommandResponse {
                    accepted,
                    error: if accepted {
                        String::new()
                    } else {
                        "no such model".into()
                    },
                    ..Default::default()
                }))
            }

            async fn request_shutdown(&mut self, scope: shutdown_request::Scope) -> ShutdownCall {
                panic!("no shutdown request was expected, got {scope:?}")
            }
        }

        let mut submit = RejectingModels {
            commands: Arc::clone(&commands),
        };
        save_settings(&mut app, &mut shell, &mut submit).await;
        assert!(app.settings_open());
        assert!(app.overlay.dirty());
        assert_eq!(
            app.overlay.status,
            Some(("no such model".to_string(), StatusLevel::Error))
        );
        assert_eq!(
            app.overlay.pending(),
            vec![(
                Schema::Daemon,
                "builder_model".to_string(),
                SettingValue::Str("opus".into())
            )]
        );
        assert_eq!(
            app.settings.get("builder_provider"),
            Some(&SettingValue::Str("vibe".into()))
        );
        assert_eq!(commands.lock().unwrap().len(), 2);
        // The retry accepts what is left: one command, the overlay closes.
        let retry = Arc::new(Mutex::new(Vec::new()));
        let mut retrying = RecordingSave {
            commands: Arc::clone(&retry),
            accepted: true,
            error: "",
        };
        save_settings(&mut app, &mut shell, &mut retrying).await;
        let retry = retry.lock().unwrap();
        assert_eq!(retry.len(), 1);
        match &retry[0].action {
            Some(command_request::Action::SettingsChange(change)) => {
                assert_eq!(
                    change.change,
                    Some(Change::RoleModel(patok_proto::RoleModel {
                        role: 3,
                        model: "opus".into()
                    })),
                    "{change:?}"
                );
            }
            other => panic!("expected a SettingsChange command, got {other:?}"),
        }
        assert!(!app.settings_open());
        assert!(app.overlay.drafts.is_empty());
        assert_eq!(
            app.settings.get("builder_model"),
            Some(&SettingValue::Str("opus".into()))
        );
    }

    /// A save with nothing drafted just closes the overlay: no RPC, no
    /// request.
    #[tokio::test]
    async fn save_settings_with_no_drafts_closes_the_overlay_without_a_request() {
        let (_temp, mut shell) = shell();
        let mut app = app();
        app.open_settings();
        let mut submit = UnusedSave;
        save_settings(&mut app, &mut shell, &mut submit).await;
        assert!(!app.settings_open());
        assert!(app.overlay.drafts.is_empty());
    }

    /// A click and the Enter key on the Save row are indistinguishable end
    /// to end: both return `SaveSettings` over the identical pre-dispatch
    /// state, and the one shared dispatch both input paths reach through
    /// [`handle_input`] leaves the identical applied state with the identical
    /// recorded command.
    #[tokio::test]
    async fn a_click_and_the_enter_key_on_the_save_row_run_the_same_save_flow() {
        // The mouse path: a left click on the dialog's Save row (row 0).
        let (mut clicked, body) = confirm_app();
        assert_eq!(
            clicked.on_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                body.x + 2,
                body.y
            )),
            Action::SaveSettings
        );
        // The keyboard path: Enter on the selected Save row.
        let (mut pressed, _body) = confirm_app();
        assert_eq!(
            pressed.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::SaveSettings
        );
        // Pre-dispatch: identical state, the dialog gone in both.
        for app in [&mut clicked, &mut pressed] {
            assert!(!app.confirm_open());
            assert!(app.settings_open());
            assert_eq!(
                app.overlay.pending(),
                vec![(
                    Schema::Daemon,
                    "builder_model".to_string(),
                    SettingValue::Str("opus".into())
                )]
            );
        }
        // Both dispatches run the same flow with the same kind of applier.
        let (_temp_clicked, mut shell_clicked) = shell();
        let (_temp_pressed, mut shell_pressed) = shell();
        let clicked_commands = Arc::new(Mutex::new(Vec::new()));
        let pressed_commands = Arc::new(Mutex::new(Vec::new()));
        let mut clicked_submit = RecordingSave {
            commands: Arc::clone(&clicked_commands),
            accepted: true,
            error: "",
        };
        let mut pressed_submit = RecordingSave {
            commands: Arc::clone(&pressed_commands),
            accepted: true,
            error: "",
        };
        save_settings(&mut clicked, &mut shell_clicked, &mut clicked_submit).await;
        save_settings(&mut pressed, &mut shell_pressed, &mut pressed_submit).await;
        assert!(!clicked.settings_open());
        assert!(!pressed.settings_open());
        assert!(clicked.overlay.drafts.is_empty());
        assert!(pressed.overlay.drafts.is_empty());
        assert_eq!(clicked.settings, pressed.settings);
        let clicked_commands = clicked_commands.lock().unwrap();
        let pressed_commands = pressed_commands.lock().unwrap();
        assert_eq!(*clicked_commands, *pressed_commands);
        match &clicked_commands[0].action {
            Some(command_request::Action::SettingsChange(change)) => {
                assert_eq!(
                    change.change,
                    Some(Change::RoleModel(patok_proto::RoleModel {
                        role: 3,
                        model: "opus".into()
                    })),
                    "{change:?}"
                );
            }
            other => panic!("expected a SettingsChange command, got {other:?}"),
        }
    }

    /// One way the delete dialog's confirm can arrive (D1.1).
    enum Confirm {
        /// A left click on the dialog's Delete row.
        DeleteRow,
        /// A left click on the footer's Confirm button.
        FooterButton,
        /// The Enter key, the parity control.
        Enter,
    }

    /// Runs one confirmed delete end to end through the shared input dispatch
    /// (D1.1) -- `d` opens the dialog, one draw makes its rects real, the
    /// confirm input goes through [`handle_input`] -- and reports the commands
    /// the engine was asked, the flow the dispatch returned, the status before
    /// the confirm and the app after it.
    async fn confirmed_delete(
        soft_stop: bool,
        confirm: Confirm,
    ) -> (Vec<CommandRequest>, Flow, Option<String>, App) {
        let (_temp, mut shell) = shell();
        let mut app = four_task_app();
        if soft_stop {
            app.apply(EngineEvent::PhaseChanged {
                phase: Phase::Running,
            });
            assert_eq!(app.on_key(key('q')), Action::Quit);
            shutdown_accepted(&mut app, shutdown_request::Scope::Soft);
            assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
            // The idle->busy flip points the focus at the output frame and
            // the cursor follows the run; the delete key belongs to the task
            // list, so the setup takes both back.
            app.focus = FrameFocus::Tasks;
            app.task_cursor = Some(1);
        }
        // `d` opens the dialog through the same input path the loop uses; it
        // dispatches no action and asks the engine for nothing.
        let mut unused = UnusedSave;
        let flow = handle_input(&mut app, TermEvent::Key(key('d')), &mut shell, &mut unused)
            .await
            .unwrap();
        assert!(matches!(flow, Flow::Continue));
        assert!(app.delete_open());
        // Draw once on a real (test) terminal, so the dialog's rects are the
        // ones the renderer recorded, not zero rects.
        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        terminal.draw(|frame| ui::render(frame, &app)).unwrap();
        let event = match confirm {
            Confirm::DeleteRow => {
                let body = app.delete.body.get();
                TermEvent::Mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    body.x + 3,
                    body.y,
                ))
            }
            Confirm::FooterButton => {
                let button = footer_button_rects(
                    app.delete.footer.get(),
                    &[("Enter", "Confirm"), ("Esc", "Cancel")],
                )[0];
                TermEvent::Mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    button.x + button.width / 2,
                    button.y,
                ))
            }
            Confirm::Enter => TermEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        };
        let status_before = app.status.clone();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let mut rpc = RecordingSave {
            commands: Arc::clone(&commands),
            accepted: true,
            error: "",
        };
        let flow = handle_input(&mut app, event, &mut shell, &mut rpc)
            .await
            .unwrap();
        let commands = commands.lock().unwrap().clone();
        (commands, flow, status_before, app)
    }

    /// D1.1: a mouse-confirmed delete submits the remove command to the engine
    /// exactly like the Enter key -- on the Delete row, on the footer's
    /// Confirm button and on Enter, each both while idle and during a pending
    /// soft stop. Before the shared dispatch existed, the event loop's mouse
    /// arm had no `ChangeTask` case and its wildcard dropped the action, so
    /// the dialog closed and the task stayed; the dispatch now names every
    /// variant, so no input path can drop one. All six cases run and collect
    /// their failures before any assert, so one run shows every broken case.
    #[tokio::test]
    async fn a_mouse_confirmed_delete_submits_the_remove_command() {
        let expected = CommandRequest {
            action: Some(command_request::Action::RemoveTask(RemoveTask {
                id: "T1.2".into(),
            })),
        };
        let mut failures = Vec::new();
        for soft_stop in [false, true] {
            for (name, confirm) in [
                ("Delete row click", Confirm::DeleteRow),
                ("footer Confirm click", Confirm::FooterButton),
                ("Enter key", Confirm::Enter),
            ] {
                let state = if soft_stop {
                    "a pending soft stop"
                } else {
                    "idle"
                };
                let case = format!("{name} while {state}");
                let (commands, flow, status_before, app) =
                    confirmed_delete(soft_stop, confirm).await;
                if commands != vec![expected.clone()] {
                    failures.push(format!("{case}: engine was asked {commands:?}"));
                }
                if !matches!(flow, Flow::Continue) {
                    failures.push(format!("{case}: the dispatch did not keep looping"));
                }
                if app.delete_open() {
                    failures.push(format!("{case}: the dialog stayed open"));
                }
                if app.status != status_before {
                    failures.push(format!(
                        "{case}: the status changed from {status_before:?} to {:?}",
                        app.status
                    ));
                }
                if app.run.soft_stop_pending != soft_stop
                    || app.run.stop_buttons != soft_stop.then_some(StopButtons::SoftStop)
                {
                    failures.push(format!("{case}: the pending soft stop moved"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
