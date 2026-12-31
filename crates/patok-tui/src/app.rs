//! Shell state and its transitions. Pure: no I/O, so it is tested without a terminal.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::time::{Duration, Instant, SystemTime};

use patok_config::{EnumSpelling, SettingValue, Theme as ThemeKey, TuiSettings};
use patok_core::event::{
    AgentRole, AgentSlot, ModelCatalogStatus, Phase, ProviderCatalog, Snapshot, Usage,
};
use patok_core::output::{DEFAULT_OUTPUT_LIMIT, LineKind, LineOrigin, Pane};
use patok_core::pipeline::PipelineState;
use patok_core::scenario::{ProjectScan, Scenario};
use patok_core::task::Task;
use patok_providers::ProviderKind;
use ratatui::layout::Rect;

use crate::dialog_editor::DialogEditor;
use crate::modal::{Modal, ModalStack};
use crate::model_picker::{ModelPicker, PickerOutcome};
use crate::overlay::{
    Entry, Row, Schema, SettingsOverlay, StatusLevel, clamp_focus, group_entries, truecolor_choice,
};
use crate::reader::ReaderState;
use crate::terminal::TerminalState;
use crate::theme::{Theme, theme_modal_groups};
use crate::view::FrameFocus;

/// The research agent's queue-creation run that the TUI sends (T69.1): the
/// NeedsQueue bootstrap from main-screen Enter (T5.5). The engine's gap scan
/// (`AddTasksScan`) is no longer sent by the shell since T5.5 removed the
/// dialog's QueueComplete empty submit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueRun {
    /// Main-screen Enter in the NeedsQueue scenario sends it: the research
    /// agent creates the initial queue from the spec.
    Bootstrap,
}

impl QueueRun {
    /// The informational request text the shell sends along with the run's
    /// kind; the engine's queue-creation prompt is self-contained.
    pub fn request(self) -> &'static str {
        match self {
            Self::Bootstrap => "Scan the project and create an initial task queue",
        }
    }
}

/// What the key handler asks the driver to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    StartBuild,
    /// Soft-stop the build loop (SOFT scope): the current task finishes, no
    /// further task starts, the engine keeps running and the shell stays open.
    Quit,
    /// Interrupt the run: cancel the current task and stop the build loop
    /// now; the engine returns to idle and the app keeps running. While idle
    /// (the plain `q`) it is the true quit: the NOW shutdown exits the engine.
    Interrupt,
    /// Cancel a pending soft stop (Esc while one is pending): the driver sends
    /// the `CancelSoftStop` command, and the build loop continues with the
    /// next pending task once the running task finishes.
    CancelSoftStop,
    /// Leave the shell; the engine keeps running.
    Detach,
    /// Soft-stop the engine, start a fresh one and reattach. Only ever user-initiated.
    Restart,
    /// Send the add-task dialog's text to the engine as an `AddTasks` command.
    SubmitTasks(String),
    /// Start a research queue-creation run (T69.1): main-screen Enter (and
    /// its chip) in the NeedsQueue scenario sends the Research agent, which
    /// investigates the project and appends the resulting tasks. It is no
    /// longer a dialog submit (T5.5).
    ResearchQueue(QueueRun),
    /// Run one discovery round now: Enter while the engine is idle sends the
    /// `RunDiscovery` command when no uncompleted task remains (T46.1).
    RunDiscovery,
    /// Append the add dialog's plain-add text (unchecked "Use agent to add",
    /// or any busy engine, T5.2/T5.3) as the next task line of TASKS.md:
    /// the engine normalizes the confirmed text into a
    /// well-formed unchecked task line -- adding the checkbox and the next
    /// `T<N>.1` id when missing, keeping an already formatted line -- and
    /// appends it under its task-file lock, with no agent session, no
    /// planner, no discovery; the engine's reconcile picks the line up
    /// right away.
    InjectTask(String),
    /// Replace the description of task `id` with the edit dialog's text
    /// (T4.3): the engine keeps the id, the checkbox and the progress token
    /// and refuses a done, running or missing task and a multi-line text.
    EditTask {
        id: String,
        description: String,
    },
    /// The settings overlay closed with nothing left to apply (a clean close or a
    /// discard).
    CloseSettings,
    /// Apply and persist every drafted change: daemon fields through the engine's settings-change flow, tui
    /// fields directly by the shell; the driver closes the overlay once every
    /// draft is applied.
    SaveSettings,
    /// Keep the theme the picker previewed and persist it as the tui config's
    /// `theme` value through the shell's read-modify-write (T43.1). The app
    /// state already carries the theme; the driver only writes the file.
    SaveTheme(ThemeKey),
    /// S-Tab on the main view (T60.1): flip the run mode to its other value
    /// (`sprint` <-> `continuous`) by sending it through the engine's
    /// settings-change flow, so it validates, persists and reports back like
    /// an overlay save. Carries the newly selected mode's name.
    SetRunMode(String),
    /// Discover the named provider's models now (T8.1): the model picker opened
    /// for a provider whose catalog is absent, not discovered or failed. The open
    /// picker updates from the resulting catalog events.
    DiscoverModels(String),
    /// A structural change to the selected task line (T4.2): the driver sends
    /// the matching engine command for the task `id`, and on accept the cursor
    /// follows the task.
    ChangeTask {
        id: String,
        change: TaskChange,
    },
    /// A profile command (T8.3): the settings overlay's Profile row switches
    /// the selected profile at once through the engine's existing profile
    /// command -- not as a draft, so nothing here waits for the save choice.
    Profile(patok_core::settings::ProfileAction),
    /// Copy text to the clipboard (T23.1): a completed mouse drag selection
    /// over the agent output. The driver writes it out of band -- an OSC 52
    /// sequence plus the first available helper tool -- without touching the
    /// engine.
    Copy(String),
}

/// A structural change to one task line (T4.2), sent as the matching engine command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskChange {
    Remove,
    MoveUp,
    MoveDown,
    Indent,
    Outdent,
}

impl TaskChange {
    /// The past participle the refusal messages use.
    pub(crate) fn verb(self) -> &'static str {
        match self {
            TaskChange::Remove => "removed",
            TaskChange::MoveUp | TaskChange::MoveDown => "moved",
            TaskChange::Indent => "indented",
            TaskChange::Outdent => "outdented",
        }
    }
}

/// The m menu's choices (the `m` key, which replaced the status bar's
/// secondary key-hint chips): what the rows do, in the order they render --
/// Interactive, Settings, Theme, Detach, then Stop only while a build runs,
/// then Quit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuChoice {
    /// Open the interactive provider picker -- the `I` binding's action.
    Interactive,
    /// Open the settings overlay -- the `?` binding's action.
    Settings,
    /// Open the theme picker -- the `t` binding's action.
    Theme,
    /// Detach -- the `d` binding's action.
    Detach,
    /// Open the stop dialog -- the Esc binding's action, so it joins only
    /// while a build runs, matching that binding's scope.
    StopBuild,
    /// Quit -- the `q` binding's action.
    Quit,
}

impl MenuChoice {
    pub fn label(self) -> &'static str {
        match self {
            MenuChoice::Interactive => "Interactive",
            MenuChoice::Settings => "Settings",
            MenuChoice::Theme => "Theme",
            MenuChoice::Detach => "Detach",
            MenuChoice::StopBuild => "Stop",
            MenuChoice::Quit => "Quit",
        }
    }

    /// The one-line explanation rendered after the label.
    pub fn detail(self) -> &'static str {
        match self {
            MenuChoice::Interactive => "open a provider CLI session",
            MenuChoice::Settings => "open the settings overlay",
            MenuChoice::Theme => "pick the colour theme",
            MenuChoice::Detach => "leave the engine running",
            MenuChoice::StopBuild => "open the stop dialog",
            MenuChoice::Quit => "stop the app",
        }
    }
}

/// The m menu's rows, top to bottom (Interactive first, so the default
/// selection, `MenuState::selected = 0`, lands on it); the menu's selected row
/// indexes this list. The stop entry joins only while a build runs (`running`)
/// and sits directly above Quit -- it keeps its build-only scope even though
/// the Esc binding covers planner and discovery runs too (T142.1) -- so the
/// key handler's clamp and the renderer read one list.
pub fn menu_entries(running: bool) -> Vec<MenuChoice> {
    let mut entries = vec![
        MenuChoice::Interactive,
        MenuChoice::Settings,
        MenuChoice::Theme,
        MenuChoice::Detach,
    ];
    if running {
        entries.push(MenuChoice::StopBuild);
    }
    entries.push(MenuChoice::Quit);
    entries
}

/// The status shown while a soft stop is pending (the first `q` or the stop
/// dialog's soft-stop choice, before the running task finishes). It says only
/// what is happening: the keys that act on the pending stop are clickable
/// buttons in the button bar while the state lasts (SPEC section 14, T20.6),
/// not instructions inside the message.
pub const SOFT_STOP_PENDING: &str =
    "Soft stop requested -- the build stops after the current task; the app keeps running.";

/// The status shown while an engine restart lasts (the `r` key on a version
/// mismatch, through the restart's soft-stop phase). It says only what is
/// happening: the detach key is a clickable button in the button bar while
/// the state lasts (SPEC section 14, T20.6), not an instruction inside the
/// message. The restart's soft drain re-assigns it on every progress update
/// (R20.8), so the engine's soft-stop progress text never replaces it.
pub const RESTART_PENDING: &str = "Restarting the engine -- it finishes the current task first.";

/// Which state's buttons the button bar shows while a stop-family state lasts
/// (SPEC section 14, T20.6). `run.stopping` also covers the idle quit and the
/// interrupt, whose messages carry no buttons, so the buttons need their own
/// state field: it is set when the state starts and cleared when it ends,
/// independent of the message (which `[x]` can hide while the state lasts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopButtons {
    /// A soft stop is pending: the bar shows `Esc resume` and `q interrupt`
    /// (T27.2 dropped the `d detach` button; detach lives in the m menu).
    SoftStop,
    /// An engine restart is in flight: the bar shows `d detach`.
    Restart,
}

/// Which modal the shared dialog input drives: the modals are the
/// same input box -- same styling, same cursor and multi-line editing, same
/// cancel behaviour -- they differ only in their title, watermark, primary
/// label and what confirming does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogKind {
    /// The add-task dialog (`a`): the scenario-driven submit of T74.1, which
    /// sends the text to the engine's planner or discovery flow.
    #[default]
    Add,
    /// The edit-task dialog (`e`, T4.3): prefilled with the selected pending
    /// task's description; confirming sends it to the engine's edit command.
    Edit,
}

/// The model picker's state: the picker and the role-dialog agent row it was
/// opened from -- the role index into [`crate::agents::ROLES`] and the agent
/// index within the role's list -- so a choice knows which entry of the
/// dialog's list to draft, and `Custom` can open the dialog's own text buffer.
pub(crate) struct ModelPickerState {
    pub(crate) role: usize,
    pub(crate) agent: usize,
    pub(crate) picker: ModelPicker,
}

/// The theme picker modal's state (T43.1, T116.1) -- its own modal state,
/// distinct from the settings overlay's: the built-in themes grouped into a
/// foldable Dark group followed by a foldable Light group (both expanded on
/// open), the selection's position among the visible entries (the group
/// headers and the expanded groups' rows, in list order), the theme that was
/// active when the modal opened (Esc restores it exactly), the live preview
/// applied to the whole shell while browsing, and the body rect recorded at
/// the last render for mouse hit-testing.
#[derive(Default)]
pub struct ThemeModal {
    /// The selected entry's index into the visible list (headers plus the
    /// expanded groups' rows); a header selection never previews or commits.
    pub selected: usize,
    /// Per-group expanded flag, parallel to [`theme_modal_groups`]; both
    /// groups open expanded.
    pub expanded: [bool; 2],
    pub original: ThemeKey,
    pub preview: Option<ThemeKey>,
    /// The modal's body rect at the last render; mouse hit-testing reads it.
    pub area: Cell<Rect>,
    /// The modal's bottom line rect at the last render; its buttons' mouse
    /// hit-testing reads it (T59.1).
    pub footer: Cell<Rect>,
    /// The modal's close button rect at the last render (T66.1); a click on
    /// it runs the modal's Esc key.
    pub close: Cell<Rect>,
}

impl ThemeModal {
    /// The picker's visible entries in display order: the Dark header and its
    /// rows while expanded, then the Light header and its rows while expanded
    /// -- the same shared fold mechanism the settings overlay's sections use.
    pub(crate) fn entries(&self) -> Vec<Entry<&'static str>> {
        let groups = theme_modal_groups();
        let rows = [groups[0].1.as_slice(), groups[1].1.as_slice()];
        group_entries(&rows, &self.expanded)
            .into_iter()
            .map(|entry| entry.map_row(|name| *name))
            .collect()
    }

    /// The selected entry. The visible list is never empty -- every group
    /// always renders its header -- so this never fails.
    pub(crate) fn selected_entry(&self) -> Entry<&'static str> {
        let entries = self.entries();
        entries[clamp_focus(self.selected, entries.len())]
    }

    /// Flips a group's fold and clamps the selection into the (possibly
    /// shortened) visible list; folding never hides a header, so the
    /// selection always stays on a visible entry.
    pub(crate) fn toggle(&mut self, group: usize) {
        if let Some(flag) = self.expanded.get_mut(group) {
            *flag = !*flag;
        }
        let len = self.entries().len();
        self.selected = clamp_focus(self.selected, len);
    }
}

/// The run state the event reducer (`App::apply`) writes: the
/// engine's phase and run flags, the active agent, provider and model, the
/// task list and the output pane. Grouped (finding 19) so the reducer's state
/// reads as one thing instead of a dozen flat fields.
pub struct RunState {
    pub phase: Phase,
    /// The planner is running.
    pub planning: bool,
    /// A discovery round is running.
    pub discovering: bool,
    pub stopping: bool,
    /// The button-bar buttons shown while a stop-family state lasts (SPEC
    /// section 14, T20.6); `None` in every other state, including the idle
    /// quit and the interrupt that `stopping` also covers.
    pub stop_buttons: Option<StopButtons>,
    /// The engine accepted this shell's soft stop, and it has not completed,
    /// been cancelled or been replaced by an accepted NOW stop (R20.9). It
    /// differs from `stopping`, which also covers the idle quit, interrupt
    /// and restart: the soft-stop buttons show only while this flag is set.
    pub soft_stop_pending: bool,
    /// This shell holds a shutdown stream of its own (its `q` or interrupt
    /// was accepted and has not completed, D22.1). Events and shutdown
    /// progress arrive on separate streams with no ordering between them, so
    /// a `SoftStopChanged` that ends the stop must not clear this shell's
    /// message before its own `Complete` update arrives -- a focused message
    /// frame would lose focus (`settle_focus`), which it does not today;
    /// the `Complete` replaces the message anyway.
    pub own_shutdown_stream: bool,
    /// The engine's active agent ("planner" during the plan stage, "builder" afterwards);
    /// announced by `AgentChanged` events and replayed with the recent events (T11.1).
    pub agent: String,
    /// Name of the engine's active provider; empty when unknown.
    pub provider: String,
    /// The engine's configured model name; empty when the provider picks its default.
    pub model: String,
    /// The configured provider and model behind [`RunState::provider`] and
    /// [`RunState::model`]: the baseline the output frame title restores to after
    /// a session that runs on another provider (a reviewer under a `claude`
    /// reviewer provider) ends.
    pub config_provider: String,
    pub(crate) config_model: String,
    pub current_task: Option<String>,
    pub completed: usize,
    pub(crate) usage: Option<Usage>,
    pub tasks: Vec<Task>,
    /// IDs of tasks appended since the last key press or build start; shown highlighted.
    pub(crate) new_tasks: Vec<String>,
    pub output: Pane,
    /// Per-agent tabs for multi-agent execution.
    pub tabs: Option<crate::tabs::AgentTabs>,
}

/// The session timer's clock (T42.1): the active session's start, the
/// construction-time epoch anchor that maps the engine's epoch milliseconds
/// onto the shell's `Instant` clock, and the render clock the timer reads.
/// Grouped (finding 19) so the timer's state moves as one thing.
pub struct SessionClock {
    /// The active session's start: `Some` from the moment the engine leaves
    /// idle until it returns, `None` while idle. A session is a build, planner
    /// or discovery run (the same classification `is_idle` makes).
    /// `AgentChanged.started_ms` is authoritative and re-anchors the timer on
    /// every stage announcement mid-build (T42.1), so the timer and the
    /// finished line derive from the engine-recorded session timing; flag
    /// flips only fill a missing anchor or clear it (T131.1).
    pub session_start: Option<Instant>,
    /// The start of the whole run, for the rail's timer: set once by the
    /// first engine-recorded agent start (or the idle→busy flip) and kept
    /// across stage changes, so it spans plan, build and discovery. Cleared
    /// when the engine returns to idle.
    pub overall_start: Option<Instant>,
    /// One epoch anchor captured at construction, mapping the engine's epoch
    /// milliseconds onto the shell's `Instant` clock (T42.1).
    epoch_anchor: (SystemTime, Instant),
    /// The render clock the timer reads; the driver refreshes it before every
    /// frame. Tests that leave it still get a deterministic `00:00`.
    pub now: Cell<Instant>,
}

impl SessionClock {
    /// Captures the epoch anchor and starts the render clock.
    fn new() -> Self {
        Self {
            session_start: None,
            overall_start: None,
            epoch_anchor: (SystemTime::now(), Instant::now()),
            now: Cell::new(Instant::now()),
        }
    }

    /// The instant the engine's epoch-millisecond timestamp falls on, mapped
    /// through the construction-time anchor (T42.1). A session that started
    /// before this shell attached maps to the instant before it, clamped to
    /// the anchor when the clock cannot reach back that far.
    pub(crate) fn anchored(&self, started_ms: u64) -> Instant {
        let (epoch, at) = self.epoch_anchor;
        let epoch_ms = epoch
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(started_ms);
        let delta = Duration::from_millis(epoch_ms.abs_diff(started_ms));
        if epoch_ms >= started_ms {
            at.checked_sub(delta).unwrap_or(at)
        } else {
            at + delta
        }
    }

    /// The active session's elapsed time on the render clock; `None` with no
    /// anchor. The idle gate stays with the caller, which owns the
    /// classification.
    fn elapsed(&self) -> Option<Duration> {
        self.since(self.session_start)
    }

    /// The whole run's elapsed time on the render clock; `None` with no anchor.
    fn overall_elapsed(&self) -> Option<Duration> {
        self.since(self.overall_start)
    }

    fn since(&self, start: Option<Instant>) -> Option<Duration> {
        start.map(|start| {
            let now = self.now.get();
            if now >= start {
                now - start
            } else {
                Duration::ZERO
            }
        })
    }
}

/// The render-side layout caches the ui module writes through `&App` at every
/// render (finding 19): the frames' largest useful scrolls, the rects the
/// mouse hit-tests read and the status bar's chip rects. The `Cell`
/// interior mutability is load-bearing -- `render` takes `&App`.
#[derive(Default)]
pub struct LayoutCache {
    /// Largest useful scroll at the last render; keeps `scroll` from running past the top.
    pub max_scroll: Cell<usize>,
    /// Largest useful task scroll at the last render.
    pub task_max_scroll: Cell<usize>,
    /// The follow view's top row at the last render, before any wheel scroll; the
    /// cursor's view moves from here as little as it can.
    pub task_follow: Cell<usize>,
    /// The agent output frame's rect at the last render; mouse hit-testing reads it.
    pub output_area: Cell<Rect>,
    /// The task list frame's rect at the last render; mouse hit-testing reads it.
    pub tasks_area: Cell<Rect>,
    /// The task list's content rect at the last render (T18.2); a left click
    /// inside it selects the row under the pointer, and a click on the
    /// already selected row of an already focused list opens the task reader.
    /// A collapsed frame records the zero rect, which contains no position,
    /// so a click on its single line misses naturally.
    pub task_rows: Cell<Rect>,
    /// The first visible task index at the last render, after any wheel
    /// scroll (T18.2); a row click maps its content row through this offset
    /// to the task index.
    pub task_offset: Cell<usize>,
    /// The largest scroll below the follow view at the last render (T19.1):
    /// how far a scroll bar click on the task list frame can jump past the
    /// auto view.
    pub task_below_max: Cell<usize>,
    /// The agent output frame's scroll bar rect at the last render (T19.1);
    /// a left click on it jumps the view proportionally without moving the
    /// focus. The zero rect a bar-less render records -- content that fits,
    /// a collapsed frame -- contains no position, so a click misses
    /// naturally.
    pub output_bar: Cell<Rect>,
    /// The task list frame's scroll bar rect at the last render (T19.1); a
    /// left click on it jumps the view proportionally without moving the
    /// focus. The zero rect a bar-less render records contains no position,
    /// so a click misses naturally.
    pub task_bar: Cell<Rect>,
    /// The message frame's rect at the last render (SPEC section 14, T20.1);
    /// mouse hit-testing reads it. The zero rect a message-less render
    /// records contains no position, so a click misses naturally.
    pub message_area: Cell<Rect>,
    /// The message frame's `[x]` button rect at the last render (SPEC
    /// section 14, T20.2); a left click on it hides the message without
    /// changing any other state. The zero rect a button-less render records
    /// -- no message, or a frame too narrow to hold the button -- contains
    /// no position, so a click misses naturally.
    pub message_close: Cell<Rect>,
    /// The status bar's m menu chip rect at the last render (T133.1); a left
    /// click on it opens the m menu (the m key's action) and a click while
    /// the menu is open closes it. The zero rect a chip-less render records
    /// -- a pair dropped for width -- contains no real position, so a click
    /// misses naturally.
    pub menu_chip: Cell<Rect>,
    /// The status bar's idle Enter chip rect at the last render (T134.1); a
    /// left click on it runs the Enter key's action through `enter_key` --
    /// it starts the build loop while pending tasks remain and runs a
    /// discovery round once the queue is complete. The zero rect a chip-less
    /// render records -- a pair dropped for width, a busy engine -- contains
    /// no real position, so a click misses naturally.
    pub enter_chip: Cell<Rect>,
    /// The status bar's running Esc stop chip rect at the last render
    /// (T134.1); a left click on it runs the Esc key's action while a build
    /// runs -- it opens the stop dialog. The zero rect a chip-less render
    /// records -- a pair dropped for width, any other engine state --
    /// contains no real position, so a click misses naturally.
    pub stop_chip: Cell<Rect>,
    /// The status bar's soft-stop Esc resume chip rect at the last render
    /// (SPEC section 14, T20.6); a left click on it runs the Esc key's action
    /// while a soft stop is pending -- it cancels the stop. The zero rect a
    /// chipless render records -- any state but a pending soft stop -- contains
    /// no real position, so a click misses naturally.
    pub resume_chip: Cell<Rect>,
    /// The status bar's soft-stop q interrupt chip rect at the last render
    /// (SPEC section 14, T20.6); a left click on it runs the q key's action
    /// while a soft stop is pending -- a second q interrupts the run. The zero
    /// rect a chipless render records contains no real position, so a click
    /// misses naturally.
    pub interrupt_chip: Cell<Rect>,
    /// The status bar's detach chip rect at the last render (SPEC section 14,
    /// T20.6); a left click on it runs the d key's action while a soft stop is
    /// pending or an engine restart is in flight -- it detaches the shell. The
    /// zero rect a chipless render records contains no real position, so a
    /// click misses naturally.
    pub detach_chip: Cell<Rect>,
    /// The rail's rect at the last render.
    pub pipeline_area: Cell<Rect>,
    /// The whole screen's rect at the last render; the terminal modal sizes
    /// its first PTY from it.
    pub screen: Cell<Rect>,
    /// The agent tabs' rects at the last render, for mouse hit-testing;
    /// cleared on every output render so no stale rect survives.
    pub tab_areas: std::cell::RefCell<Vec<(AgentSlot, Rect)>>,
    /// The per-pane wrapped-row cache (D33.1): each pane's lines keep their
    /// cumulative wrapped row counts, so a frame builds styled rows only for
    /// the visible range. The `RefCell` is needed because `render` takes
    /// `&App`, like the `Cell` fields above. An engine restart replaces the
    /// `App`, which discards the cache.
    pub(crate) rows: std::cell::RefCell<crate::row_cache::RowCache>,
}

/// The stop dialog's state (Esc pressed while a build runs, T46.1): its
/// selected row and the rects its mouse hit-testing reads. Grouped (finding
/// 19) like the modal's own state; whether it is open lives on the modal
/// stack.
#[derive(Default)]
pub struct StopState {
    /// The stop dialog's selected row; indexes [`STOP_CHOICES`].
    pub selected: usize,
    /// The stop dialog's bottom line rect at the last render; its buttons'
    /// mouse hit-testing reads it (T59.1).
    pub footer: Cell<Rect>,
    /// The stop dialog's close button rect at the last render (T66.1); a click
    /// on it runs the dialog's Esc key.
    pub close: Cell<Rect>,
    /// The stop dialog's body rect at the last render (T148.1); its rows'
    /// mouse hit-testing reads it -- a pointer move over a choice row moves
    /// the selection there, and a left click selects and runs that row's
    /// Enter.
    pub body: Cell<Rect>,
}

/// The delete-confirmation dialog's state (`d` on a pending task, T7.2): the
/// pending task id, its selected row and the rects its mouse hit-testing
/// reads. Whether it is open lives on the modal stack.
#[derive(Default)]
pub struct DeleteState {
    /// The pending task id that Enter on Delete removes.
    pub id: String,
    /// The selected row; indexes `DELETE_CHOICES`.
    pub selected: usize,
    /// The bottom line rect at the last render; its buttons' mouse hit-testing reads it.
    pub footer: Cell<Rect>,
    /// The close button rect at the last render; a click on it runs the Esc key.
    pub close: Cell<Rect>,
    /// The body rect at the last render; its rows' mouse hit-testing reads it.
    pub body: Cell<Rect>,
}

/// The m menu's state (the `m` key, from any engine state): its selected
/// row and the rects its mouse hit-testing reads. Grouped (finding 19) like
/// the modal's own state; whether it is open lives on the modal stack.
#[derive(Default)]
pub struct MenuState {
    /// The m menu's selected row; indexes [`menu_entries`].
    pub selected: usize,
    /// The m menu's bottom line rect at the last render; its buttons' mouse
    /// hit-testing reads it (T59.1).
    pub footer: Cell<Rect>,
    /// The m menu's close button rect at the last render (T66.1); a click on
    /// it runs the menu's Esc key.
    pub close: Cell<Rect>,
    /// The m menu's body rect at the last render (T137.1); its rows' mouse
    /// hit-testing reads it -- a left click on a rendered row selects and
    /// runs that entry.
    pub body: Cell<Rect>,
}

/// The interactive provider picker's state (the `I` key): the providers it
/// lists with their availability, its selected row and the rects its mouse
/// hit-testing reads. Grouped (finding 19) like the other modals' state;
/// whether it is open lives on the modal stack.
#[derive(Default)]
pub struct InteractivePickerState {
    /// The picker's selected row; indexes [`Self::providers`].
    pub selected: usize,
    /// Every provider of the capability table, in table order, with whether
    /// its program was on the search path when the picker opened.
    pub providers: Vec<(ProviderKind, bool)>,
    /// The `PATH` the availability lookup searches when the picker opens:
    /// seeded from the environment, overridable so tests need no `set_var`.
    pub search_path: Option<OsString>,
    /// The picker's bottom line rect at the last render; its buttons' mouse
    /// hit-testing reads it.
    pub footer: Cell<Rect>,
    /// The picker's close button rect at the last render; a click on it runs
    /// the picker's Esc key.
    pub close: Cell<Rect>,
    /// The picker's body rect at the last render; its rows' mouse
    /// hit-testing reads it -- a pointer move over a row moves the selection
    /// there, and a left click selects and runs that row's Enter.
    pub body: Cell<Rect>,
}

/// The add-task / edit-task dialog's state (T74.1, T4.3): the shared
/// multi-line editor, which modal the open dialog is, the dialog's status
/// line, the add dialog's session-lived "Use agent to add" checkbox and the
/// rects its mouse hit-testing reads. Grouped (finding 19) like
/// the other modals' state; whether it is open lives on the modal stack.
#[derive(Default)]
pub struct DialogState {
    /// The dialog's multi-line text editor: the buffer, its cursor,
    /// the Up/Down goal column and the wrap width the renderer reports
    /// (T154.2). The buffer is kept when the dialog is closed.
    pub editor: DialogEditor,
    /// Which modal the open dialog is: the add-task or the edit-task
    /// dialog. Pinned back to [`DialogKind::Add`] whenever the add-task
    /// dialog opens, so a reopen never inherits the edit kind.
    pub kind: DialogKind,
    /// The id of the task being edited (T4.3); only meaningful while `kind`
    /// is [`DialogKind::Edit`].
    pub edit_id: String,
    /// The add draft set aside while the edit dialog uses the shared
    /// editor (T4.3); put back when the edit dialog closes.
    pub(crate) parked: Option<DialogEditor>,
    /// A one-line message in the dialog (empty input, command errors).
    pub status: Option<String>,
    /// The dialog's bottom line rect at the last render; its buttons' mouse
    /// hit-testing reads it (T59.1).
    pub footer: Cell<Rect>,
    /// The dialog's close button rect at the last render (T66.1); a click on
    /// it runs the dialog's Esc key.
    pub close: Cell<Rect>,
    /// The add dialog's "Use agent to add" checkbox (T5.1): unchecked by
    /// default and kept in memory for the TUI session only -- never reset on
    /// open, close or submit, and never persisted.
    pub use_agent: bool,
    /// The checkbox row's rect at the last render (T5.1); a left click on it
    /// toggles `use_agent`. The zero rect while the open dialog is not the
    /// add kind.
    pub agent_toggle: Cell<Rect>,
}

/// How a shell treats slotted multi-agent output on its main stream (T29.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MainStream {
    /// The interactive shell: a member agent's own output stays on its tab;
    /// the main stream keeps the orchestrator's output (unlabelled) and the
    /// started/finished status lines.
    Shell,
    /// Headless output and the history writer: the labelled stream, `[n]`
    /// prefixes and all, exactly as [`patok_core::output::Pane::apply`]
    /// produces it.
    Labelled,
}

/// The main output pane's line limit from the attach snapshot's settings
/// readout (T31.1): the `output_line_limit` daemon key in `Shell` mode, and
/// the default in `Labelled` mode -- that pane is only a streaming scratch
/// buffer, and a very small limit would evict lines before the printer
/// drains them, losing or gluing together stdout lines. A missing key, a
/// zero or a non-whole-number value also falls back to the default.
fn output_line_limit(settings: &BTreeMap<String, SettingValue>, mode: MainStream) -> usize {
    if mode == MainStream::Labelled {
        return DEFAULT_OUTPUT_LIMIT;
    }
    match settings.get("output_line_limit") {
        Some(SettingValue::Uint(value)) if *value > 0 => {
            usize::try_from(*value).unwrap_or(usize::MAX)
        }
        _ => DEFAULT_OUTPUT_LIMIT,
    }
}

pub struct App {
    pub(crate) project: String,
    /// The open modals, one stack (finding 20, the rest): the bottom modal
    /// first, the top modal -- the one that wins keys, mouse and the top
    /// pixel layer -- last. See [`crate::modal::ModalStack`] for which
    /// combinations are legitimately open together.
    pub(crate) modals: ModalStack,
    /// The focused frame of the merged view; it takes all the free space. Defaults
    /// to the task list while the engine is idle and the agent output while a run
    /// is active.
    pub focus: FrameFocus,
    /// The frame the focus returns to when a focused message frame disappears
    /// (SPEC section 14, T20.3): stored by `set_focus` on entering the message
    /// frame and kept current by `sync_focus` across idle/busy flips;
    /// `settle_focus` reads it.
    pub message_return: FrameFocus,
    /// The scanned project facts behind the idle scenario.
    pub project_status: ProjectScan,
    pub engine_version: String,
    /// The engine's build differs from this shell's (set once, on attach).
    pub version_mismatch: bool,
    /// The transient status message (rejections, quit progress), shown in
    /// the message frame below the task list while it is set (SPEC section
    /// 14, T20.1); the button bar below keeps its buttons either way.
    pub status: Option<String>,
    /// Visual lines scrolled up from the bottom; 0 follows the live output.
    pub scroll: usize,
    /// Task rows scrolled up from the follow view: the auto view while
    /// `task_cursor` is `None`, otherwise the view that keeps the cursor in sight;
    /// 0 follows.
    pub task_scroll: usize,
    /// Task rows scrolled down past the follow view (T19.1): where a scroll
    /// bar click on the task list frame jumps below the auto view, which the
    /// wheel alone never reaches; 0 stays at or above it. At most one of
    /// `task_scroll` and `task_below` is non-zero.
    pub task_below: usize,
    /// The Tasks frame's selected row (T4.1), an index into `run.tasks`; `None`
    /// until the first j/k/Up/Down press in the focused Tasks frame. Until then
    /// the selection follows the first pending task.
    pub task_cursor: Option<usize>,
    /// The engine-reduced run state: the phase, the run flags, the active
    /// agent, provider and model, the task list and the output pane.
    pub run: RunState,
    /// How slotted multi-agent output reaches the main stream (T29.1); set at
    /// construction, before the recent-event replay.
    pub main_stream: MainStream,
    /// The session timer's clock.
    pub clock: SessionClock,
    /// The render-side layout caches the ui module writes.
    pub layout: LayoutCache,
    /// The stop dialog's state.
    pub stop: StopState,
    /// The delete-confirmation dialog's state (T7.2).
    pub delete: DeleteState,
    /// The m menu's state.
    pub menu: MenuState,
    /// The interactive provider picker's state.
    pub interactive: InteractivePickerState,
    /// The embedded provider terminal, while a session exists -- maximized or
    /// minimized (T13.1).
    pub(crate) terminal: Option<TerminalState>,
    /// The add-task / edit-task dialog's state.
    pub dialog: DialogState,
    /// The settings overlay's interaction state.
    pub overlay: SettingsOverlay,
    /// The theme picker modal's state (T43.1), distinct from the overlay.
    pub theme_modal: ThemeModal,
    /// The model picker's state while its modal is open (T4.4).
    pub(crate) model_picker: Option<ModelPickerState>,
    /// The task reader popup's state (SPEC section 13, T18.1).
    pub(crate) reader: ReaderState,
    /// The shell's tui-schema settings as the overlay renders them; refreshed by the
    /// driver after every load, reload and apply.
    pub tui: TuiSettings,
    /// The engine-reported daemon readout: every registry field with its effective value
    /// (seeded from the attach snapshot, updated by every `ConfigChanged`), which the
    /// overlay's rows and any run-mode display read from.
    pub settings: BTreeMap<String, SettingValue>,
    /// Override sources for daemon settings: maps field keys to their source names.
    pub daemon_overrides: BTreeMap<String, String>,
    /// Override sources for tui settings: maps field keys to their source names.
    pub tui_overrides: BTreeMap<String, String>,
    /// The engine-reported pipeline rail: seeded from the
    /// attach snapshot and updated by every `PipelineChanged`; rendered by the pipeline
    /// rail of T50.1.
    pub pipeline: PipelineState,
    /// The engine-reported model catalog, keyed by provider slug: seeded from the
    /// attach snapshot and updated by every `ModelCatalogChanged`. Read by the model
    /// picker (T4.3); a provider without an entry has not been discovered.
    pub model_catalog: BTreeMap<String, ProviderCatalog>,
    /// The selected non-default profile name, or `None` for the default profile.
    pub profile: Option<String>,
    /// Every profile name defined across the config files, sorted (T8.3): seeded
    /// from the attach snapshot and updated by every `ProfilesChanged`. The
    /// settings overlay's Profile row cycles through this list.
    pub profiles: Vec<String>,
    /// The mouse drag selection over the agent output (T23.1): the last
    /// render's view and the stored selection. The `RefCell` interior
    /// mutability is load-bearing -- `render` takes `&App`.
    pub(crate) selection: std::cell::RefCell<crate::selection::SelectionState>,
}

impl App {
    /// Builds the shell state in the `Shell` main-stream mode. Production
    /// attaches through [`App::with_main_stream`] with an explicit mode; this
    /// delegate stays on the test surface.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(snapshot: Snapshot, engine_version: String) -> Self {
        Self::with_main_stream(snapshot, engine_version, MainStream::Shell)
    }

    /// Builds the shell state from the attach snapshot in the given main-stream
    /// mode (T29.1). The mode is set before the recent-event replay, so the
    /// replayed output lands on the stream the mode implies.
    pub fn with_main_stream(
        snapshot: Snapshot,
        engine_version: String,
        main_stream: MainStream,
    ) -> Self {
        // The pane's limit comes from the snapshot's settings readout, read
        // before `snapshot.settings` moves into the app and before the
        // recent-event replay (T31.1).
        let line_limit = output_line_limit(&snapshot.settings, main_stream);
        let mut app = Self {
            project: snapshot.project_dir,
            modals: ModalStack::new(),
            focus: FrameFocus::Tasks,
            message_return: FrameFocus::Tasks,
            project_status: ProjectScan::default(),
            engine_version,
            version_mismatch: false,
            status: None,
            scroll: 0,
            task_scroll: 0,
            task_below: 0,
            task_cursor: None,
            run: RunState {
                phase: snapshot.phase,
                planning: false,
                discovering: false,
                stopping: false,
                stop_buttons: None,
                soft_stop_pending: false,
                own_shutdown_stream: false,
                agent: AgentRole::Builder.as_str().into(),
                provider: snapshot.provider.clone(),
                model: snapshot.model.clone(),
                config_provider: snapshot.provider,
                config_model: snapshot.model,
                current_task: snapshot.current_task,
                completed: 0,
                usage: None,
                tasks: snapshot.tasks,
                new_tasks: Vec::new(),
                output: Pane::with_limit(line_limit),
                tabs: None,
            },
            main_stream,
            clock: SessionClock::new(),
            layout: LayoutCache::default(),
            stop: StopState::default(),
            delete: DeleteState::default(),
            menu: MenuState::default(),
            interactive: InteractivePickerState {
                search_path: std::env::var_os("PATH"),
                ..InteractivePickerState::default()
            },
            terminal: None,
            dialog: DialogState {
                editor: DialogEditor::default(),
                kind: DialogKind::Add,
                edit_id: String::new(),
                parked: None,
                status: None,
                footer: Cell::new(Rect::default()),
                close: Cell::new(Rect::default()),
                use_agent: false,
                agent_toggle: Cell::new(Rect::default()),
            },
            overlay: SettingsOverlay::default(),
            theme_modal: ThemeModal::default(),
            model_picker: None,
            reader: ReaderState::default(),
            tui: TuiSettings::default(),
            settings: snapshot.settings,
            daemon_overrides: snapshot.overrides.clone(),
            tui_overrides: BTreeMap::new(),
            pipeline: snapshot.pipeline,
            model_catalog: snapshot
                .model_catalog
                .into_iter()
                .map(|catalog| (catalog.provider.clone(), catalog))
                .collect(),
            profile: snapshot.profile.clone(),
            profiles: snapshot.profiles.clone(),
            selection: std::cell::RefCell::new(crate::selection::SelectionState::default()),
        };
        for event in snapshot.recent {
            app.apply(event);
        }
        // Replayed history is not this session's work.
        app.run.completed = 0;
        app.run.new_tasks.clear();
        app.run.planning = snapshot.planning;
        app.run.discovering = snapshot.discovering;
        // The snapshot's stop state wins over the replayed events (D22.1): a
        // replayed `SoftStopChanged` may disagree with it, and a replayed
        // `PlanningChanged { planning: false }` may have cleared the message
        // a pending soft stop puts back. Resetting first also lets
        // `soft_stop_changed`'s own guards see a clean state.
        app.run.stopping = false;
        app.run.soft_stop_pending = false;
        app.run.stop_buttons = None;
        if app.status.as_deref() == Some(SOFT_STOP_PENDING) {
            app.status = None;
        }
        app.soft_stop_changed(snapshot.soft_stop_pending);
        // A replayed `AgentChanged` already anchored the timer to the engine's
        // session start, so a shell attaching mid-run shows the true elapsed
        // time; only an unanchored busy attach counts from here (T42.1). An
        // idle snapshot clears any anchor a replayed `AgentChanged` from a
        // finished session left behind, so the next run starts fresh (T131.1).
        if app.is_idle() {
            app.clock.session_start = None;
            app.clock.overall_start = None;
        } else {
            let now = app.clock.now.get();
            app.clock.session_start.get_or_insert(now);
            app.clock.overall_start.get_or_insert(now);
        }
        // After replaying recent events, restore the snapshot's profile state to
        // ensure an older replayed event does not override the current one.
        app.profile = snapshot.profile.clone();
        app.profiles = snapshot.profiles.clone();
        app.focus = app.state_focus();
        app
    }

    /// Returns the override source for a setting key in a given schema, if any.
    pub fn override_source(&self, schema: crate::overlay::Schema, key: &str) -> Option<&str> {
        match schema {
            crate::overlay::Schema::Daemon => self.daemon_overrides.get(key).map(|s| s.as_str()),
            crate::overlay::Schema::Tui => self.tui_overrides.get(key).map(|s| s.as_str()),
        }
    }

    /// Sets the override map for a schema, dropping any drafts for keys that
    /// have just become overridden and closing any open editors on those rows.
    pub fn set_overrides(&mut self, schema: crate::overlay::Schema, map: BTreeMap<String, String>) {
        let old_map = match schema {
            crate::overlay::Schema::Daemon => std::mem::replace(&mut self.daemon_overrides, map),
            crate::overlay::Schema::Tui => std::mem::replace(&mut self.tui_overrides, map),
        };

        let new_map = match schema {
            crate::overlay::Schema::Daemon => &self.daemon_overrides,
            crate::overlay::Schema::Tui => &self.tui_overrides,
        };
        // A newly overridden provider also drops its role's drafted model, and
        // a newly overridden model drops the provider draft, so a locked key
        // never saves half of a pair the dialog drafted together.
        for key in new_map.keys().filter(|key| !old_map.contains_key(*key)) {
            if let Some(role) = key.strip_suffix("_provider") {
                self.overlay.drafts.remove(&format!("{role}_model"));
            }
            if let Some(role) = key.strip_suffix("_model") {
                self.overlay.drafts.remove(&format!("{role}_provider"));
            }
        }
        self.overlay.lock_fields(new_map);
        // Close the dialog's custom-model buffer if its row became read-only.
        if let Some(dialog) = self.overlay.role_dialog.as_mut()
            && dialog.custom.is_some()
            && crate::agents::agent_override_source(new_map, dialog.role, dialog.focus).is_some()
        {
            dialog.custom = None;
            dialog.status = None;
        }
    }

    /// Compares the engine's reported build version with this shell's own.
    pub fn check_version(&mut self, shell_version: &str) {
        self.version_mismatch = self.engine_version != shell_version;
    }

    /// Moves the frame focus to `frame` (SPEC section 14, T20.3): entering the
    /// message frame from another frame stores the current focus in
    /// [`App::message_return`], so [`App::settle_focus`] can return it when the
    /// message frame disappears. New messages never come through here --
    /// assigning `status` takes no focus.
    pub(crate) fn set_focus(&mut self, frame: FrameFocus) {
        if frame == FrameFocus::Message && self.focus != FrameFocus::Message {
            self.message_return = self.focus;
        }
        self.focus = frame;
    }

    /// Reconciles the focus with the message frame's visibility (SPEC section
    /// 14, T20.3): when the message frame holds the focus but no message is set
    /// any more, the focus returns to the frame it came from. `status` is
    /// assigned directly in many places, so instead of a setter this runs at
    /// the end of every input dispatch (`on_key`, `on_mouse`, `apply`) and
    /// before every draw in the event loop, which covers the async writers.
    pub fn settle_focus(&mut self) {
        if self.focus == FrameFocus::Message && self.status.is_none() {
            self.focus = self.message_return;
        }
    }

    /// Applies a `SoftStopChanged` event (D22.1): the engine's pending soft
    /// stop becomes visible to this shell -- a shell that attached during the
    /// stop, or a second shell while another requested it -- and clears when
    /// the stop is cancelled or completes, even without this shell's own
    /// shutdown stream. Two guards keep the states that already drive
    /// themselves exactly as they are:
    ///
    /// 1. The shell that requested the stop already set its own state, so
    ///    its own event changes nothing -- and does not re-show a message
    ///    hidden with `[x]`.
    /// 2. A shell in its own NOW interrupt, idle quit or restart (`stopping`
    ///    without a pending soft stop) ignores late events: they must not
    ///    alter a state its own shutdown stream drives.
    pub fn soft_stop_changed(&mut self, pending: bool) {
        if pending == self.run.soft_stop_pending {
            return;
        }
        if self.run.stopping && !self.run.soft_stop_pending {
            return;
        }
        self.run.stopping = pending;
        self.run.soft_stop_pending = pending;
        self.run.stop_buttons = pending.then_some(StopButtons::SoftStop);
        if pending {
            self.status = Some(SOFT_STOP_PENDING.into());
        } else if self.status.as_deref() == Some(SOFT_STOP_PENDING) && !self.run.own_shutdown_stream
        {
            // No shutdown stream of this shell's own is coming to replace
            // the message, so the event clears it (D22.1).
            self.status = None;
        }
    }

    /// A shell-side notice line in the main pane (e.g. a config reload warning).
    pub(crate) fn shell_notice(&mut self, text: impl Into<String>) {
        self.push(LineOrigin::Orchestrator, LineKind::Notice, text.into());
    }

    pub fn is_new_task(&self, id: &str) -> bool {
        self.run.new_tasks.iter().any(|t| t == id)
    }

    /// The Tasks frame's selected row, an index into `run.tasks`: the cursor
    /// clamped to the list, or the first pending task (the last row when all are
    /// done) until the cursor moves; `None` for an empty list. The row the task
    /// actions (T4.2, T4.3) act on.
    pub fn selected_task_index(&self) -> Option<usize> {
        let last = self.run.tasks.len().checked_sub(1)?;
        Some(match self.task_cursor {
            Some(c) => c.min(last),
            None => self.run.tasks.iter().position(|t| !t.done).unwrap_or(last),
        })
    }

    /// The engine-reported run mode shown as the status line's second chip; "sprint"
    /// until the engine reports one, so old-engine
    /// attaches render sanely. `ConfigChanged` and `on_settings_applied` keep it
    /// in sync; the shell only mirrors the reported value.
    pub fn run_mode(&self) -> &str {
        self.settings
            .get("run_mode")
            .and_then(SettingValue::as_str)
            .unwrap_or("sprint")
    }

    /// The colour theme the renderers use, resolved from the shell's tui settings
    /// (T34.1). Every render path reads this; no code outside `theme.rs` constructs
    /// a colour literal. Resolved on call, so a config reload is picked up without
    /// extra plumbing. While the theme picker is open, its live preview overrides
    /// the committed setting (T43.1): the whole shell recolours from the preview,
    /// and `tui.theme` stays the persisted truth, so a config-file reload cannot
    /// race the preview and the preview cannot outlive the modal.
    pub fn theme(&self) -> Theme {
        let key = match (self.modals.contains(Modal::Theme), self.theme_modal.preview) {
            (true, Some(preview)) => preview,
            _ => self.tui.theme,
        };
        Theme::resolve(key, self.tui.truecolor)
    }

    /// The engine is idle: no build, planner or discovery run is active. The scenario
    /// is re-derived and the task list takes the default focus in this state.
    pub fn is_idle(&self) -> bool {
        self.run.phase == Phase::Startup && !self.run.planning && !self.run.discovering
    }

    /// The active session's elapsed time, recomputed on every render; `None`
    /// while the engine is idle.
    pub fn session_elapsed(&self) -> Option<Duration> {
        if self.is_idle() {
            return None;
        }
        self.clock.elapsed()
    }

    /// The whole run's elapsed time (plan, build and discovery together),
    /// recomputed on every render; `None` while the engine is idle. The rail
    /// shows this, the output frame shows the active agent's
    /// [`session_elapsed`](Self::session_elapsed).
    pub fn overall_elapsed(&self) -> Option<Duration> {
        if self.is_idle() {
            return None;
        }
        self.clock.overall_elapsed()
    }

    /// The live startup scenario: the scanned file facts
    /// combined with the engine-reported task counts, so every queue change re-derives
    /// it without a rescan.
    pub fn scenario(&self) -> Scenario {
        let pending = self.run.tasks.iter().filter(|t| !t.done).count();
        patok_core::scenario::classify(
            self.project_status.has_code,
            self.project_status.task_file,
            pending,
            self.run.tasks.len(),
        )
    }

    /// Flips the add dialog's "Use agent to add" checkbox (T5.1); ignored while
    /// the engine is busy (T5.3), when the box is disabled.
    pub(crate) fn toggle_use_agent(&mut self) {
        if !self.agent_available() {
            return;
        }
        self.dialog.use_agent = !self.dialog.use_agent;
    }

    /// The dialog's primary button label: "Save" for the edit dialog, always
    /// "Submit" for the add dialog since T5.5 removed the scenario-driven
    /// Start/Scan labels.
    pub fn primary_label(&self) -> &'static str {
        match self.dialog.kind {
            DialogKind::Edit => "Save",
            DialogKind::Add => "Submit",
        }
    }

    /// The label for main-screen Enter's action, shared by the Tasks frame
    /// hints and the status-bar chip so both match `enter_key`.
    pub(crate) fn enter_label(&self) -> &'static str {
        if self.run.tasks.iter().any(|t| !t.done) {
            "start"
        } else if self.scenario() == Scenario::NeedsQueue {
            "create queue"
        } else {
            "run discovery"
        }
    }

    /// Whether the settings overlay is open (rendered above everything else).
    #[cfg(any(test, feature = "test-support"))]
    pub fn settings_open(&self) -> bool {
        self.modals.contains(Modal::Overlay)
    }

    /// Whether the stop dialog is open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stop_open(&self) -> bool {
        self.modals.contains(Modal::Stop)
    }

    /// Whether the delete-confirmation dialog is open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn delete_open(&self) -> bool {
        self.modals.contains(Modal::Delete)
    }

    /// Whether the m menu is open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn menu_open(&self) -> bool {
        self.modals.contains(Modal::Menu)
    }

    /// Whether the interactive provider picker is open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn picker_open(&self) -> bool {
        self.modals.contains(Modal::InteractivePicker)
    }

    /// Whether the add-task / edit-task dialog is open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn dialog_open(&self) -> bool {
        self.modals.contains(Modal::Dialog)
    }

    /// Whether the theme picker is open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn theme_open(&self) -> bool {
        self.modals.contains(Modal::Theme)
    }

    /// Whether the model picker is open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn model_picker_open(&self) -> bool {
        self.modals.contains(Modal::ModelPicker)
    }

    /// Whether the settings overlay's unsaved-changes dialog is open.
    #[cfg(any(test, feature = "test-support"))]
    pub fn confirm_open(&self) -> bool {
        self.modals.contains(Modal::Confirm)
    }

    /// The open modals, bottom first: the render order, the bottom layer
    /// drawn first and the top modal last.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_modals(&self) -> Vec<Modal> {
        self.modals.iter().collect()
    }

    /// Opens the m menu (the `m` key): a refused push (another modal
    /// already open) is a no-op, so the selection is left alone.
    pub(crate) fn open_menu(&mut self) {
        if self.modals.push(Modal::Menu) {
            self.menu.selected = 0;
        }
    }

    /// Opens interactive mode: the `I` key, the m menu's Interactive entry
    /// and the status bar's `I` chip all call it. While a session is
    /// minimized (T13.1) it restores that session instead of opening the
    /// picker, so no second session starts; otherwise it opens the provider
    /// picker, reading each provider's availability from the search path
    /// once; a refused push (another modal already open) is a no-op. Choosing
    /// a provider opens its terminal.
    pub(crate) fn open_interactive(&mut self) {
        if self.terminal_minimized() {
            self.restore_terminal();
            return;
        }
        if !self.modals.push(Modal::InteractivePicker) {
            return;
        }
        let path = self.interactive.search_path.as_deref();
        self.interactive.providers = ProviderKind::VARIANTS
            .iter()
            .map(|&(kind, _)| (kind, kind.interactive_available_in(path)))
            .collect();
        self.interactive.selected = self
            .interactive
            .providers
            .iter()
            .position(|&(_, available)| available)
            .unwrap_or(0);
    }

    /// Opens the stop dialog (Esc while a run is active): a refused push
    /// (another modal already open) is a no-op, so the selection is left
    /// alone.
    pub(crate) fn open_stop(&mut self) {
        if self.modals.push(Modal::Stop) {
            self.stop.selected = 0;
        }
    }

    /// Opens the settings overlay with fresh per-open state: a refused push
    /// (another modal already open) is a no-op, so the overlay's state is
    /// left alone.
    pub(crate) fn open_settings(&mut self) {
        if self.modals.push(Modal::Overlay) {
            self.overlay.reset();
            self.overlay.sync_readout(&self.settings);
        }
    }

    /// Closes the settings overlay, whatever state it is in, together with
    /// the unsaved-changes dialog stacked on it.
    pub fn close_settings(&mut self) {
        self.modals.pop(Modal::Overlay);
        self.model_picker = None;
        self.overlay.discard();
    }

    /// Opens the model picker for `provider` over the role dialog (or the
    /// settings overlay), on the role's agent `agent` with `current` as its
    /// model (SPEC section 8). A refused push leaves the state untouched.
    /// Returns `DiscoverModels` when the provider's catalog is absent, not
    /// discovered or failed, so the open picker fills in from the catalog
    /// events; a `Ready` or `Pending` catalog needs no request.
    pub(crate) fn open_model_picker(
        &mut self,
        role: usize,
        agent: usize,
        provider: &str,
        current: &str,
    ) -> Action {
        if !self.modals.push(Modal::ModelPicker) {
            return Action::None;
        }
        self.model_picker = Some(ModelPickerState {
            role,
            agent,
            picker: ModelPicker::new(provider, current),
        });
        match self.model_catalog.get(provider).map(|c| c.status) {
            None | Some(ModelCatalogStatus::NotDiscovered | ModelCatalogStatus::Failed) => {
                Action::DiscoverModels(provider.to_string())
            }
            Some(ModelCatalogStatus::Ready | ModelCatalogStatus::Pending) => Action::None,
        }
    }

    /// Applies one picker outcome: a choice drafts the agent's model through
    /// the dialog's shared list write, `Custom` opens the dialog's own
    /// custom-model buffer, `Close` just closes.
    ///
    /// A choice edits only the overlay draft: nothing is applied until the
    /// close dialog saves, which is also why Esc has nothing to restore. The
    /// override and the index bounds are rechecked here because both can
    /// change while the picker is open (an override arriving live, a config
    /// reload shrinking the list).
    pub(crate) fn finish_model_picker(&mut self, outcome: PickerOutcome) -> Action {
        if matches!(outcome, PickerOutcome::Stay) {
            return Action::None;
        }
        self.modals.pop(Modal::ModelPicker);
        let Some(state) = self.model_picker.take() else {
            return Action::None;
        };
        let agents = crate::agents::role_agents(&self.overlay, state.role);
        // A config reload can shrink the list while the picker is open.
        if state.agent >= agents.len() {
            return Action::None;
        }
        // An override can appear while the picker is open: the row is read-only.
        if crate::agents::agent_override_source(&self.daemon_overrides, state.role, state.agent)
            .is_some()
        {
            return Action::None;
        }
        match outcome {
            PickerOutcome::Stay | PickerOutcome::Close => {}
            PickerOutcome::Choose(value) => {
                let mut agents = agents;
                let provider = agents[state.agent].provider.clone();
                // A choice that would duplicate another agent's pair is
                // refused with a message on the dialog's status line, the
                // value unchanged (SPEC section 8).
                if crate::agents::duplicates_another(&agents, state.agent, &provider, &value) {
                    if let Some(dialog) = self.overlay.role_dialog.as_mut() {
                        dialog.status = Some(crate::agents::duplicate_message(&provider, &value));
                    }
                    return Action::None;
                }
                agents[state.agent].model = value;
                crate::agents::write_role_agents(
                    &mut self.overlay,
                    &self.daemon_overrides,
                    state.role,
                    &agents,
                    state.agent == 0,
                );
                self.overlay.status = None;
                if let Some(dialog) = self.overlay.role_dialog.as_mut() {
                    dialog.status = None;
                }
            }
            PickerOutcome::Custom => {
                // The dialog's own text buffer, prefilled with the current
                // value; the overlay's inline editor cannot serve a list entry.
                if let Some(dialog) = self.overlay.role_dialog.as_mut() {
                    dialog.focus = state.agent;
                    dialog.custom = Some(state.picker.current().to_owned());
                    dialog.status = Some("Custom model -- Enter commits, Esc cancels".to_string());
                }
            }
        }
        Action::None
    }

    /// One entry's current value: the drafted change when one exists (the overlay
    /// edits drafts, not the live settings), otherwise the engine-reported readout
    /// for daemon fields and the shell's tui mirror for tui fields (`truecolor` as
    /// its auto/on/off choice).
    pub(crate) fn setting_value(&self, entry: Entry<Row>) -> Option<SettingValue> {
        let Entry::Row(row) = entry else {
            return None;
        };

        if let Some(draft) = self.overlay.drafts.get(row.key) {
            return Some(draft_display(row.key, draft));
        }
        match row.schema {
            Schema::Daemon => self.settings.get(row.key).cloned(),
            Schema::Tui => match row.key {
                "theme" => Some(SettingValue::Str(self.tui.theme.as_str().into())),
                "truecolor" => Some(SettingValue::Str(
                    truecolor_choice(self.tui.truecolor).into(),
                )),
                "preview_wrap" => Some(SettingValue::Bool(self.tui.preview_wrap)),
                "update_channel" => {
                    Some(SettingValue::Str(self.tui.update_channel.as_str().into()))
                }
                _ => None,
            },
        }
    }

    /// One drafted change was applied and persisted (the driver calls this once per
    /// drafted change as the save flow reports success): the readout follows and the
    /// draft is spent. The engine's own `ConfigChanged` broadcast arrives later and
    /// is idempotent.
    pub fn on_settings_applied(&mut self, schema: Schema, field: &str, value: SettingValue) {
        if schema == Schema::Daemon {
            self.settings.insert(field.to_string(), value);
        }
        if self.modals.contains(Modal::Overlay) {
            self.overlay.settle_draft(field, &self.settings);
        }
    }

    /// One drafted change was rejected (validation or persistence error): the
    /// reason shows in the overlay's status line and the draft stays, so a retry
    /// can pick the save choice again. With the overlay closed (a run-mode flip
    /// sent from the main view, T60.1), the reason shows in the status bar.
    pub fn on_settings_rejected(&mut self, error: String) {
        if self.modals.contains(Modal::Overlay) {
            self.overlay.status = Some((error, StatusLevel::Error));
        } else {
            self.status = Some(error);
        }
    }
}

/// Turns a drafted value into what the overlay renders and cycles: `truecolor` is
/// drafted in its stored shape (`Bool`/`Unset`) but displays as its auto/on/off
/// choice, like the shell's live mirror does.
fn draft_display(key: &str, value: &SettingValue) -> SettingValue {
    if key == "truecolor" {
        return SettingValue::Str(truecolor_choice(value.as_bool()).into());
    }
    value.clone()
}
