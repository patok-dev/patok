//! Mouse input (finding 19, the rest, in
//! docs/private/structure-review-followup.md): the main view's mouse
//! handler and the frame scrolling behind it, plus the task cursor's
//! movement (T4.1), split out of `app`. The open
//! modal stack swallows every event first; the modals' own mouse handling
//! lives in `modal`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use patok_core::event::Phase;
use patok_core::output::Pane;
use ratatui::layout::{Position, Rect};

use crate::app::{Action, App, StopButtons};
use crate::hit::{chip_clicked, frame_at, left_click_in};
use crate::modal::ModalLayer;
use crate::selection::{PaneKey, Selection};
use crate::view::FrameFocus;

/// The scroll target a left click on a frame's scroll bar jumps to (T19.1):
/// the clicked track row mapped proportionally onto `0..=max_start`, rounded
/// to the nearest row, so the top row reaches 0 and the bottom row reaches
/// `max_start`. A one-row track has no travel and changes nothing.
fn bar_target(position: Position, bar: Rect, max_start: usize) -> Option<usize> {
    let height = usize::from(bar.height);
    if height <= 1 {
        return None;
    }
    let row = usize::from(position.y - bar.y);
    Some((row * max_start + (height - 1) / 2) / (height - 1))
}

impl App {
    /// Scrolls one frame's content by `delta` visual lines, clamped at both ends by
    /// the frame's last-rendered range; a scroll back to 0 restores auto-follow.
    fn scroll_frame(&mut self, frame: FrameFocus, delta: isize) {
        match frame {
            FrameFocus::Output => {
                self.scroll = self
                    .scroll
                    .saturating_add_signed(delta)
                    .min(self.layout.max_scroll.get());
            }
            FrameFocus::Tasks => {
                // Below the follow view (T19.1) -- where only a scroll bar
                // click jumps -- the wheel moves one row either way from
                // there; at or above it the wheel behaves as before,
                // stopping at the follow view on the way down.
                let below = self.task_below.min(self.layout.task_below_max.get());
                if below > 0 {
                    self.task_below = below
                        .saturating_add_signed(-delta)
                        .min(self.layout.task_below_max.get());
                } else {
                    self.task_below = 0;
                    self.task_scroll = self
                        .task_scroll
                        .saturating_add_signed(delta)
                        .min(self.layout.task_max_scroll.get());
                }
            }
            // T20.3: the message frame does not scroll -- text that still
            // does not fit ends in `…`.
            FrameFocus::Message => {}
        }
    }

    /// Scrolls the focused frame's content; the unfocused frame ignores the keys.
    pub(crate) fn scroll_by(&mut self, delta: isize) -> Action {
        self.scroll_frame(self.focus, delta);
        Action::None
    }

    /// Moves the Tasks frame's selected row by `delta`, clamped to the list, and
    /// brings the view back to it (T4.1).
    pub(crate) fn move_task_cursor(&mut self, delta: isize) -> Action {
        match self.selected_task_index() {
            Some(current) => {
                let last = self.run.tasks.len() - 1;
                self.task_cursor = Some(current.saturating_add_signed(delta).min(last));
                self.task_scroll = 0;
                self.task_below = 0;
            }
            None => self.task_cursor = None,
        }
        Action::None
    }

    /// Mouse events on the merged view: a click inside one of the two frames
    /// focuses it, and a left click on a task row selects it -- a click on
    /// the already selected row of an already focused list opens the task
    /// reader (SPEC section 13, T18.2) --; a click on the status bar's
    /// interactive chips runs the action its key triggers -- the m menu chip
    /// opens the m menu (T133.1), the idle Enter chip starts the build loop,
    /// bootstraps the queue (NeedsQueue) or runs a discovery round,
    /// and the running Esc stop chip opens the stop dialog (T134.1) -- and
    /// while a soft stop is pending or an engine restart is in flight the
    /// state's buttons join them (SPEC section 14, T20.6): the soft stop's
    /// Esc resume and q interrupt chips (T27.2 dropped its d detach chip) and
    /// the restart's d detach chip each run their key through the key path
    /// -- and a
    /// wheel step scrolls the frame the pointer is over, one line per step,
    /// without moving the focus. A left click on a frame's scroll bar
    /// (T19.1) -- the bar on its right border column while the content
    /// overflows -- jumps the view proportionally to the clicked track row,
    /// again without moving the focus. A minimized interactive session (T13.1)
    /// shows as one line above the status bar: a left press anywhere on the
    /// line restores the same session (T26.2), and every other event on the
    /// line changes nothing. Events outside both frames and open modals change
    /// nothing. Every open modal handles its own mouse events and
    /// swallows the rest, so nothing underneath reacts while it is open: the
    /// theme picker keeps its row hover and click behaviour (T43.1) and every
    /// modal's bottom-line buttons respond to a click on their rectangle with
    /// exactly the action their key triggers (T59.1). T20.3: the message frame
    /// joins the focus cycle -- a click inside it focuses it -- and the wheel
    /// over it scrolls nothing. T23.1: a left press and drag inside the agent
    /// output text selects it -- the drag highlights the range with the
    /// theme's selection colours and releasing the button copies the text to
    /// the clipboard (OSC 52 plus the first available helper tool) with a
    /// confirming status message. The selection is anchored to the output
    /// content, so streamed output or auto-follow during the drag does not
    /// change it; the next click, a tab switch or a terminal resize clears
    /// the highlight. A click without a drag, the wheel, the scroll bars, the
    /// tab strip and the open modals behave exactly as before. T23.2: while
    /// the button is down the rendered layout keeps the pre-press focus, so
    /// a press that focuses the output frame grows it on the release, not
    /// under the pointer -- the selection stays relative to the pressed
    /// text, and a plain click still focuses as today.
    pub fn on_mouse(&mut self, mouse: MouseEvent) -> Action {
        let action = self.dispatch_mouse(mouse);
        // T20.3: a click that hides the message ([x]) returns a focused
        // message frame's focus.
        self.settle_focus();
        action
    }

    /// T23.2: drops the layout hold a press stored on the selection, so the
    /// next render lays the frames out by the real focus again. Called on
    /// every button release and bare pointer move -- an Up a modal swallows,
    /// or one lost on the way, must not leave the layout stuck at the
    /// pre-press focus -- and on every key press.
    pub(crate) fn release_layout_hold(&self) {
        if let Some(selection) = self.selection.borrow_mut().selection.as_mut() {
            selection.held_focus = None;
        }
    }

    /// T23.2: the focus the renderers lay the frames out by. While a drag
    /// selection holds the button down after a press that focused the output
    /// frame, this is the pre-press focus (`held_focus`), so the text does
    /// not move under the pointer mid-drag; otherwise the real focus. The
    /// screen check drops the hold on a resize, which drops the selection
    /// anyway. The borrow ends inside the method: `record_view` borrows the
    /// state mutably later in the same render.
    pub(crate) fn view_focus(&self) -> FrameFocus {
        let state = self.selection.borrow();
        if self.focus == FrameFocus::Output
            && let Some(selection) = state.selection.as_ref()
            && selection.screen == self.layout.screen.get()
            && let Some(held) = selection.held_focus
        {
            return held;
        }
        self.focus
    }

    fn dispatch_mouse(&mut self, mouse: MouseEvent) -> Action {
        // T23.1: any button press drops a stored drag selection -- "clear on
        // the next click" -- before the modal check, so a click anywhere
        // clears the highlight.
        if matches!(mouse.kind, MouseEventKind::Down(_)) {
            self.selection.borrow_mut().selection = None;
        }
        // T23.2: a button release or a bare pointer move drops the layout
        // hold, before the modal check, so an Up a modal swallows -- or one
        // lost on the way -- cannot leave the layout stuck at the pre-press
        // focus.
        if matches!(mouse.kind, MouseEventKind::Up(_) | MouseEventKind::Moved) {
            self.release_layout_hold();
        }
        // Every open modal handles its own mouse events and swallows the
        // rest, so nothing underneath reacts while it is open -- the theme
        // picker keeps its row hover and click behaviour (T43.1) and every
        // modal's bottom-line buttons respond to a click on their rectangle
        // with exactly the action their key triggers (T59.1). The top of
        // the modal stack is the one modal that wins; the key dispatch and
        // the render order read the same stack (finding 20).
        if let Some(modal) = self.modals.top() {
            return modal.on_mouse(self, mouse);
        }
        // A minimized session's line (T13.1, T26.2): a left press anywhere on
        // the line restores the same session, the `[ ↑ ]` button included;
        // every other event on the line does nothing, since `frame_at`
        // returns `None` there and the status bar's chips sit on the row
        // below. The `terminal_minimized` guard keeps a stale rect from a
        // previous render from matching.
        if self.terminal_minimized()
            && self
                .terminal
                .as_ref()
                .is_some_and(|terminal| left_click_in(&mouse, terminal.line.get()))
        {
            self.restore_terminal();
            return Action::None;
        }
        let position = ratatui::layout::Position::new(mouse.column, mouse.row);
        // T20.3: the message frame joins the hit-test -- a pointer over it
        // targets the Message frame (a click focuses it, the wheel scrolls
        // nothing); everywhere else the two frames' shared hit-test decides.
        // The zero rect a message-less render records contains no position.
        let frame = if self.layout.message_area.get().contains(position) {
            Some(FrameFocus::Message)
        } else {
            frame_at(
                position,
                self.layout.output_area.get(),
                self.layout.tasks_area.get(),
            )
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if chip_clicked(&mouse, self.layout.menu_chip.get()) {
                    // The m key's open path, verbatim: the chip is its
                    // mouse alias (T133.1). Opening the menu keeps the
                    // message (SPEC section 14, T20.5), like the key.
                    self.open_menu();
                    Action::None
                } else if chip_clicked(&mouse, self.layout.enter_chip.get()) {
                    // The Enter chip is the Enter key's mouse alias
                    // (T134.1): start the build loop, bootstrap the queue
                    // (NeedsQueue) or run a discovery round, exactly the key's action -- `enter_key` carries
                    // the key's busy guard too.
                    self.enter_key()
                } else if chip_clicked(&mouse, self.layout.stop_chip.get())
                    && (self.run.phase == Phase::Running
                        || self.run.planning
                        || self.run.discovering)
                {
                    // The Esc chip is the Esc key's mouse alias (T134.1):
                    // it opens the stop dialog, the key's action while a
                    // build, planner or discovery run is active. The guard
                    // mirrors the key arm, which covers these runs too
                    // (T142.1), so the chip stays inert in any other state
                    // -- the zero rect makes those miss naturally. Opening
                    // the dialog keeps the message (T20.5), like the key.
                    self.open_stop();
                    Action::None
                } else if chip_clicked(&mouse, self.layout.resume_chip.get())
                    && self.run.stop_buttons == Some(StopButtons::SoftStop)
                {
                    // The soft-stop state's Esc resume button (SPEC section
                    // 14, T20.6): the Esc key's mouse alias -- the click runs
                    // the key through the key path, so the state change and
                    // the action match the key exactly. The state guard keeps
                    // a stale rect inert outside the pending soft stop.
                    self.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
                } else if chip_clicked(&mouse, self.layout.interrupt_chip.get())
                    && self.run.stop_buttons == Some(StopButtons::SoftStop)
                {
                    // The soft-stop state's q interrupt button (T20.6): the
                    // second q's mouse alias, run through the key path like
                    // the resume button.
                    self.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE))
                } else if chip_clicked(&mouse, self.layout.detach_chip.get())
                    && self.run.stop_buttons.is_some()
                {
                    // The restart state's d detach button (T20.6): the d
                    // key's mouse alias, run through the key path. The
                    // pending soft stop no longer shows the button (T27.2),
                    // so its chip stays the zero rect and the click misses;
                    // during a restart the event loop is inside
                    // `restart_with_input`, which hit-tests this same rect
                    // itself, so this branch serves the restart state's own
                    // handler and tests.
                    self.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
                } else if left_click_in(&mouse, self.layout.message_close.get()) {
                    // The message frame's [x] button (SPEC section 14,
                    // T20.2): a mouse button, not a key binding. It only
                    // hides the message -- hiding is clearing
                    // (`status = None`), so no other state changes and the
                    // next message shows the frame again even with the same
                    // text. The zero rect a button-less render records
                    // contains no position, so the click misses naturally.
                    self.status = None;
                    Action::None
                } else if self.layout.output_bar.get().contains(position) {
                    // A click on the output frame's scroll bar (T19.1) jumps
                    // the view proportionally to the clicked track row -- the
                    // top row to the oldest line, the bottom row to the live
                    // bottom -- without moving the focus, matching the wheel:
                    // focusing would resize the frame and move the bar from
                    // under the pointer, shifting the jump target.
                    let bar = self.layout.output_bar.get();
                    let max_start = self.layout.max_scroll.get();
                    if let Some(target) = bar_target(position, bar, max_start) {
                        self.scroll = max_start - target;
                    }
                    Action::None
                } else if self.layout.task_bar.get().contains(position) {
                    // The same jump on the task list frame's bar (T19.1):
                    // above the follow view it scrolls up, below it -- which
                    // the wheel never reaches -- it scrolls down past it. The
                    // cursor stays put.
                    let bar = self.layout.task_bar.get();
                    let follow = self.layout.task_follow.get();
                    let max_start = follow + self.layout.task_below_max.get();
                    if let Some(target) = bar_target(position, bar, max_start) {
                        self.task_scroll = follow.saturating_sub(target);
                        self.task_below = target.saturating_sub(follow);
                    }
                    Action::None
                } else {
                    // T23.1/T23.2: a press inside the output text anchors a
                    // drag selection and stores the pre-press focus as the
                    // layout hold, so the focus change below grows the frame
                    // on the release instead of moving the text under the
                    // pointer mid-drag. The focus, task and tab code below
                    // runs unchanged.
                    {
                        let mut state = self.selection.borrow_mut();
                        if state.view.rect.contains(position)
                            && !state.view.rows.is_empty()
                            && let Some(anchor) = state.view.hit(position)
                        {
                            let pane = state.view.pane;
                            state.selection = Some(Selection {
                                anchor,
                                head: None,
                                pane,
                                screen: self.layout.screen.get(),
                                pointer: (mouse.column, mouse.row),
                                held_focus: Some(self.focus),
                            });
                        }
                    }
                    // Read before the focus assignment: a click on the
                    // already selected row opens the reader only when the
                    // list was already focused (T18.2).
                    let was_focused = self.focus == FrameFocus::Tasks;
                    if let Some(frame) = frame {
                        // T20.3: focus clicks go through `set_focus`, which
                        // records the return frame when the message frame
                        // takes the focus.
                        self.set_focus(frame);
                    }
                    // A left click on a task row (SPEC section 13, T18.2).
                    // The index comes from the layout recorded before the
                    // click: focusing the list resizes the frames, so the
                    // clicked task may move on screen after the first click.
                    let rows = self.layout.task_rows.get();
                    if rows.contains(position) {
                        let index =
                            self.layout.task_offset.get() + usize::from(position.y - rows.y);
                        // A blank row below the last task only focuses.
                        if index < self.run.tasks.len() {
                            if was_focused && self.selected_task_index() == Some(index) {
                                // A click on the already selected row opens
                                // the reader on it -- the highlighted default
                                // row included when no cursor is set.
                                return self.open_reader();
                            }
                            // Select the row without moving the view: the
                            // follow anchor drops to the clicked row when it
                            // sits above it (a wheel-scrolled view) and the
                            // scroll compensates, so the next render shows
                            // the same rows. `move_task_cursor` would reset
                            // `task_scroll` and jump the view. After a bar
                            // click the view can sit below the follow view
                            // (T19.1), where `follow - offset` would
                            // underflow; anchoring the follow at the current
                            // offset keeps the same rows on screen there.
                            let offset = self.layout.task_offset.get();
                            let follow = self.layout.task_follow.get().min(index).max(offset);
                            self.layout.task_follow.set(follow);
                            self.task_scroll = follow - offset;
                            self.task_below = 0;
                            self.task_cursor = Some(index);
                        }
                    }
                    let clicked = self
                        .layout
                        .tab_areas
                        .borrow()
                        .iter()
                        .find(|(_, area)| area.contains(position))
                        .map(|(slot, _)| *slot);
                    if let (Some(slot), Some(tabs)) = (clicked, &mut self.run.tabs) {
                        tabs.select(slot);
                        self.scroll = 0;
                    }
                    Action::None
                }
            }
            // Wheel steps scroll the hovered frame only; the focus stays put.
            MouseEventKind::ScrollUp => {
                if let Some(frame) = frame {
                    self.scroll_frame(frame, 1);
                }
                Action::None
            }
            MouseEventKind::ScrollDown => {
                if let Some(frame) = frame {
                    self.scroll_frame(frame, -1);
                }
                Action::None
            }
            // T23.1: a left drag with a press stored in the output text moves
            // the selection's head, clamped into the text rect. The modal and
            // minimized-terminal early returns above stay first, so an open
            // modal swallows the drag.
            MouseEventKind::Drag(MouseButton::Left) => {
                let mut state = self.selection.borrow_mut();
                let Some(selection) = state.selection.as_ref() else {
                    return Action::None;
                };
                // Cell jitter is not a drag, and new output under a still
                // pointer must not move the head.
                if (mouse.column, mouse.row) == selection.pointer {
                    return Action::None;
                }
                let span = state.view.hit(position);
                if let (Some(span), Some(selection)) = (span, state.selection.as_mut()) {
                    selection.head = Some(span);
                    selection.pointer = (mouse.column, mouse.row);
                }
                Action::None
            }
            // T23.1: releasing the left button completes the selection. A
            // press that never dragged was a plain click and drops it;
            // otherwise the text between the anchor and the head is copied
            // and the highlight stays.
            MouseEventKind::Up(MouseButton::Left) => {
                let (range, pane) = {
                    let mut state = self.selection.borrow_mut();
                    let Some(selection) = state.selection.as_ref() else {
                        return Action::None;
                    };
                    // Never re-resolve an unchanged position: new output
                    // under a still pointer must not move the head.
                    if (mouse.column, mouse.row) != selection.pointer {
                        let span = state.view.hit(position);
                        if let (Some(span), Some(selection)) = (span, state.selection.as_mut()) {
                            selection.head = Some(span);
                            selection.pointer = (mouse.column, mouse.row);
                        }
                    }
                    let Some(selection) = state.selection.as_ref() else {
                        return Action::None;
                    };
                    (selection.range(), selection.pane)
                };
                let Some((from, to)) = range else {
                    // Pressed but never dragged: a plain click.
                    self.selection.borrow_mut().selection = None;
                    return Action::None;
                };
                let text = pane_by_key(self, pane)
                    .map(|pane| crate::selection::extract(pane, from, to))
                    .unwrap_or_default();
                if text.trim().is_empty() {
                    self.selection.borrow_mut().selection = None;
                    return Action::None;
                }
                // The highlight stays; the copy is confirmed in the message
                // frame, which may replace a pending soft-stop message.
                let lines = text.lines().count();
                self.status = Some(format!(
                    "Copied {lines} line{} to the clipboard.",
                    if lines == 1 { "" } else { "s" }
                ));
                Action::Copy(text)
            }
            _ => Action::None,
        }
    }
}

/// The pane a selection key names (T23.1): the run's own output, or one tab
/// of the agent tabs group with that id -- `None` when the group or the tab
/// is gone.
fn pane_by_key(app: &App, key: PaneKey) -> Option<&Pane> {
    match key {
        None => Some(&app.run.output),
        Some((id, slot)) => app
            .run
            .tabs
            .as_ref()
            .filter(|group| group.id == id)
            .and_then(|group| group.tabs.iter().find(|tab| tab.slot == slot))
            .map(|tab| &tab.pane),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::scroll_offset;
    use std::collections::BTreeMap;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use patok_config::SettingValue;
    use patok_core::event::Snapshot;
    use patok_core::pipeline::PipelineState;
    use ratatui::layout::Rect;

    use crate::overlay::{Entry, Schema};

    fn app() -> App {
        App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: vec![],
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

    fn press(app: &mut App, code: KeyCode) -> Action {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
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

    /// An app with the settings overlay open over a 40-row list viewport
    /// (T136.1); the close and footer rects stay zero, so clicks there miss naturally.
    fn settings_app() -> (App, Rect) {
        let mut app = app();
        app.open_settings();
        let list = Rect::new(10, 5, 60, 40);
        app.overlay.list.set(list);
        (app, list)
    }

    /// A dirty settings overlay with its unsaved-changes dialog open (T146.1):
    /// the app, the recorded list viewport and the recorded choice-rows area.
    /// The body rect lies deliberately outside the list rect so list
    /// hit-testing never interferes; its rows 0-2 are the three choices and
    /// rows 3-5 the blank padding below them.
    fn confirm_app() -> (App, Rect, Rect) {
        let (mut app, list) = settings_app();
        app.overlay
            .drafts
            .insert("builder_model".into(), SettingValue::Str("opus".into()));
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.confirm_open());
        assert_eq!(app.overlay.confirm_selected, 0);
        let body = Rect::new(0, 20, 50, 6);
        app.overlay.confirm_body.set(body);
        (app, list, body)
    }

    /// A left click on the list's `index`-th visible row.
    fn click_row(app: &mut App, list: Rect, index: usize) -> Action {
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            list.x + 2,
            list.y + index as u16,
        ))
    }

    /// The visible index of `field`'s row.
    fn visible_index(app: &App, field: &str) -> usize {
        app.overlay
            .visible()
            .iter()
            .position(|entry| matches!(entry, Entry::Row(row) if row.key == field))
            .unwrap_or_else(|| panic!("`{field}` is not visible"))
    }

    /// Wheel steps scroll the list one row per step without moving the
    /// selection, clamped at the first and the last row (T136.1).
    #[test]
    fn wheel_steps_scroll_the_list_without_moving_the_selection() {
        let (mut app, list) = settings_app();
        let len = app.overlay.visible().len();
        let height = usize::from(list.height);
        let over = (list.x + 2, list.y + 2);

        // One wheel step moves the offset exactly one row; the selection,
        // the drafts and the editor stay put.
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::ScrollDown, over.0, over.1)),
            Action::None
        );
        assert_eq!(app.overlay.scroll.get(), 1);
        assert_eq!(app.overlay.focus, 0);
        assert!(app.overlay.drafts.is_empty());
        assert!(app.overlay.editor.is_none());

        // Scrolling down past the end clamps at the last offset that still
        // fills the viewport.
        for _ in 0..len {
            app.on_mouse(mouse(MouseEventKind::ScrollDown, over.0, over.1));
        }
        assert_eq!(app.overlay.scroll.get(), len.saturating_sub(height));
        assert_eq!(app.overlay.focus, 0);

        // Scrolling back up clamps at the first row.
        for _ in 0..(len + height) {
            app.on_mouse(mouse(MouseEventKind::ScrollUp, over.0, over.1));
        }
        assert_eq!(app.overlay.scroll.get(), 0);
        assert_eq!(app.overlay.focus, 0);
        assert!(app.overlay.drafts.is_empty());
        assert!(app.overlay.editor.is_none());
    }

    /// A left click inside a list row selects it and runs its Enter key
    /// verbatim: a header folds, a Text row opens the inline editor, a Bool
    /// row drafts the toggle and a role row opens its dialog (T136.1).
    #[test]
    fn a_click_on_a_row_selects_and_runs_its_enter() {
        let (mut app, list) = settings_app();
        let full = app.overlay.visible().len();

        // A header click folds its section, and a second one unfolds it --
        // exactly Enter's behaviour on a header.
        assert_eq!(click_row(&mut app, list, 0), Action::None);
        assert_eq!(app.overlay.focus, 0);
        assert!(app.overlay.visible().len() < full);
        assert_eq!(click_row(&mut app, list, 0), Action::None);
        assert_eq!(app.overlay.visible().len(), full);

        // A Text row's click opens the same inline editor Enter opens,
        // prefilled with the row's current value (no readout yet: empty).
        let text = visible_index(&app, "auto_push_remote");
        assert_eq!(click_row(&mut app, list, text), Action::None);
        assert_eq!(app.overlay.focus, text);
        let editor = app
            .overlay
            .editor
            .take()
            .expect("the click opened the editor");
        assert_eq!(editor.field, "auto_push_remote");
        assert_eq!(editor.buffer, "");

        // A role row's click opens the role's dialog, exactly Enter does.
        // The click indexes the viewport, so the scrolled-off rows are
        // subtracted from the visible index first.
        let role = visible_index(&app, "builder_provider") - app.overlay.scroll.get();
        assert_eq!(click_row(&mut app, list, role), Action::None);
        assert_eq!(app.overlay.focus, role);
        assert!(app.modals.contains(crate::modal::Modal::RoleDialog));
        assert!(app.overlay.role_dialog.is_some());
        // Esc pops the dialog again, keeping the (empty) drafts.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.modals.contains(crate::modal::Modal::RoleDialog));

        // A Bool row's click drafts the toggle Enter drafts. The wheel
        // scrolled it into view first, so the click also proves the
        // hit-test sees the scrolled rows.
        for _ in 0..12 {
            app.on_mouse(mouse(MouseEventKind::ScrollDown, list.x + 2, list.y + 2));
        }
        let plan = visible_index(&app, "plan_enabled");
        let scrolled = plan - app.overlay.scroll.get();
        assert_eq!(click_row(&mut app, list, scrolled), Action::None);
        assert_eq!(app.overlay.focus, plan);
        assert_eq!(
            app.overlay.drafts.get("plan_enabled"),
            Some(&SettingValue::Bool(true))
        );
    }

    /// A click on a blank viewport row below the list's last entry and a
    /// click outside the list rect entirely change nothing (T136.1).
    #[test]
    fn a_click_outside_the_list_rows_does_nothing() {
        let (mut app, list) = settings_app();
        // Fold every section by clicking its header: the list holds only
        // its headers, leaving blank viewport rows below them.
        for index in 0..crate::overlay::SECTIONS.len() {
            let header = app
                .overlay
                .visible()
                .iter()
                .position(|entry| *entry == Entry::Header(index))
                .unwrap();
            assert_eq!(click_row(&mut app, list, header), Action::None);
        }
        assert_eq!(app.overlay.visible().len(), crate::overlay::SECTIONS.len());

        let before = (app.overlay.focus, app.overlay.scroll.get());
        // The ten headers fill viewport rows 0-9; the first blank row is
        // SECTIONS.len().
        assert_eq!(
            click_row(&mut app, list, crate::overlay::SECTIONS.len()),
            Action::None,
            "a blank row"
        );
        // (0, 1) is outside the list rect and below the footer line the zero
        // rects still derive their phantom buttons on.
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 1)),
            Action::None,
            "outside the list rect"
        );
        assert_eq!((app.overlay.focus, app.overlay.scroll.get()), before);
        assert!(app.overlay.drafts.is_empty());
        assert!(app.overlay.editor.is_none());
    }

    /// The inline editor is modal for the mouse too: wheel steps over the
    /// overlay are swallowed while it is open (T136.1).
    #[test]
    fn wheel_steps_are_swallowed_while_the_editor_is_open() {
        let (mut app, list) = settings_app();
        // The same Enter path a click on a Text row runs opens the editor.
        let text = visible_index(&app, "auto_push_remote");
        click_row(&mut app, list, text);
        assert!(app.overlay.editor.is_some());
        for _ in 0..5 {
            app.on_mouse(mouse(MouseEventKind::ScrollDown, list.x + 2, list.y + 2));
        }
        assert_eq!(app.overlay.scroll.get(), 0, "the editor swallows the wheel");
    }

    /// A pointer move inside a visible list row moves the selection highlight
    /// to that row without running it -- no editor, no drafts, no folds --
    /// and Enter on a hovered row opens the same inline editor the click and
    /// the keyboard paths open (T145.1).
    #[test]
    fn hovering_a_row_moves_the_selection_without_running_it() {
        let (mut app, list) = settings_app();
        let len = app.overlay.visible().len();
        for row in 0..10 {
            // The pointer rides viewport row `row`; the hit-test resolves it
            // against the current offset, so the highlight lands on the row
            // under the pointer and the follow keeps that row on screen.
            let hovered = app.overlay.scroll.get() + row;
            assert_eq!(
                app.on_mouse(mouse(
                    MouseEventKind::Moved,
                    list.x + 2,
                    list.y + row as u16
                )),
                Action::None
            );
            assert_eq!(app.overlay.focus, hovered);
            assert!(app.overlay.focus >= app.overlay.scroll.get());
            assert!(app.overlay.focus - app.overlay.scroll.get() < 10);
            assert!(app.settings_open());
            assert!(app.overlay.editor.is_none());
            assert!(app.overlay.drafts.is_empty());
            assert!(!app.confirm_open());
            assert_eq!(
                app.overlay.visible().len(),
                len,
                "a hover never folds a header"
            );
        }

        // Enter on a hovered row runs exactly the keyboard path: the same
        // inline editor the click opens, prefilled with the row's current
        // value (no readout yet: empty).
        let (mut app, list) = settings_app();
        let text = visible_index(&app, "auto_push_remote");
        assert_eq!(
            app.on_mouse(mouse(
                MouseEventKind::Moved,
                list.x + 2,
                list.y + text as u16
            )),
            Action::None
        );
        assert_eq!(app.overlay.focus, text);
        assert!(
            app.overlay.editor.is_none(),
            "the hover never activates the row"
        );
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        let editor = app
            .overlay
            .editor
            .take()
            .expect("Enter on the hovered row opens the editor");
        assert_eq!(editor.field, "auto_push_remote");
        assert_eq!(editor.buffer, "");

        // The click path is untouched by the hover (T136.1): a click on a
        // different row still selects and activates the clicked row, not
        // the hovered one.
        let (mut app, list) = settings_app();
        let header = visible_index(&app, "run_mode");
        let text = visible_index(&app, "auto_push_remote");
        assert_eq!(
            app.on_mouse(mouse(
                MouseEventKind::Moved,
                list.x + 2,
                list.y + header as u16
            )),
            Action::None
        );
        assert_eq!(app.overlay.focus, header);
        assert!(
            app.overlay.editor.is_none(),
            "the hover never activates the row"
        );
        let scrolled_text = text.saturating_sub(app.overlay.scroll.get());
        assert_eq!(click_row(&mut app, list, scrolled_text), Action::None);
        assert_eq!(app.overlay.focus, text);
        let editor = app
            .overlay
            .editor
            .take()
            .expect("the click still opens the editor");
        assert_eq!(editor.field, "auto_push_remote");
        assert_eq!(editor.buffer, "");
    }

    /// A pointer move over the blank viewport rows past the last entry, over
    /// the modal above the list rect, or outside the overlay entirely leaves
    /// the selection and the offset alone (T145.1).
    #[test]
    fn hovering_between_the_rows_or_outside_the_list_changes_nothing() {
        let (mut app, list) = settings_app();
        // Fold every section by clicking its header, exactly the T136.1
        // path: the list holds only its headers, leaving blank
        // viewport rows below them.
        for index in 0..crate::overlay::SECTIONS.len() {
            let header = app
                .overlay
                .visible()
                .iter()
                .position(|entry| *entry == Entry::Header(index))
                .unwrap();
            assert_eq!(click_row(&mut app, list, header), Action::None);
        }
        assert_eq!(app.overlay.visible().len(), crate::overlay::SECTIONS.len());

        // An observable focus the misses must leave alone.
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Moved, list.x + 2, list.y + 1)),
            Action::None
        );
        assert_eq!(app.overlay.focus, 1);
        let before = (app.overlay.focus, app.overlay.scroll.get());

        // A blank viewport row below the last header (the ten headers fill
        // rows 0-9), the border row above the recorded list rect, and a point
        // outside the overlay entirely.
        for (column, row) in [
            (list.x + 2, list.y + crate::overlay::SECTIONS.len() as u16),
            (list.x + 2, list.y - 1),
            (0, 1),
        ] {
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Moved, column, row)),
                Action::None
            );
            assert_eq!((app.overlay.focus, app.overlay.scroll.get()), before);
        }
        assert!(app.overlay.drafts.is_empty());
        assert!(app.overlay.editor.is_none());
    }

    /// Hovering the viewport's edge rows scrolls the list exactly the way
    /// the navigation keys do: the offset follows with the margin band and
    /// clamps at the first and the last row, and the walk never activates
    /// anything (T145.1).
    #[test]
    fn hovering_the_edges_of_a_long_list_scrolls_it_like_the_keys() {
        let (mut app, list) = settings_app();
        let len = app.overlay.visible().len();
        let height = usize::from(list.height);
        let bottom_row = height - 1; // bottom row index within viewport

        // Hovering the bottom viewport row from the top of the list lands
        // exactly where `bottom_row` Down presses land. With the scroll margin,
        // the offset moves to keep the row away from the edge.
        assert_eq!(
            app.on_mouse(mouse(
                MouseEventKind::Moved,
                list.x + 2,
                list.y + bottom_row as u16
            )),
            Action::None
        );
        assert_eq!(app.overlay.focus, bottom_row);
        // The scroll offset is determined by the margin; with a 40-row viewport
        // and 49 visible entries, hovering at row 39 gives offset 4.
        let expected_scroll = scroll_offset(bottom_row, len, usize::from(list.height), 0);
        assert_eq!(app.overlay.scroll.get(), expected_scroll);

        // Keeping the pointer on the bottom row walks the list down: each
        // move lands on the row the follow brought under the pointer, the
        // viewport keeps the hovered row visible, and the walk ends on the
        // last row at the last offset that still fills the viewport.
        while app.overlay.focus < len - 1 {
            assert!(app.overlay.editor.is_none());
            assert!(app.overlay.drafts.is_empty());
            let hovered = app.overlay.scroll.get() + bottom_row;
            assert_eq!(
                app.on_mouse(mouse(
                    MouseEventKind::Moved,
                    list.x + 2,
                    list.y + bottom_row as u16
                )),
                Action::None
            );
            assert_eq!(app.overlay.focus, hovered);
            assert!(app.overlay.focus >= app.overlay.scroll.get());
            assert!(app.overlay.focus - app.overlay.scroll.get() < height);
        }
        assert_eq!(app.overlay.focus, len - 1);
        assert_eq!(
            app.overlay.scroll.get(),
            len.saturating_sub(height),
            "never overshooting the clamp at the last full screen"
        );

        // Walking back up on the top viewport row ends at the first row
        // with the offset clamped at 0.
        while app.overlay.focus > 0 {
            let hovered = app.overlay.scroll.get();
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Moved, list.x + 2, list.y)),
                Action::None
            );
            assert_eq!(app.overlay.focus, hovered);
            assert!(app.overlay.focus >= app.overlay.scroll.get());
            assert!(app.overlay.focus - app.overlay.scroll.get() < height);
        }
        assert_eq!(app.overlay.focus, 0);
        assert_eq!(
            app.overlay.scroll.get(),
            0,
            "never overshooting the clamp at the first row"
        );
    }

    /// The inline editor is modal for the pointer moves too: a hover is
    /// swallowed while it is open.
    #[test]
    fn hovering_is_swallowed_while_the_editor_is_open() {
        let (mut app, list) = settings_app();
        let text = visible_index(&app, "auto_push_remote");
        click_row(&mut app, list, text);
        assert!(app.overlay.editor.is_some());
        for row in 0..10 {
            assert_eq!(
                app.on_mouse(mouse(
                    MouseEventKind::Moved,
                    list.x + 2,
                    list.y + row as u16
                )),
                Action::None
            );
            assert_eq!(app.overlay.focus, text);
            assert!(app.overlay.editor.is_some());
        }

        // The draft stays drafted; the dialog's own hover behaviour is
        // covered by the T146.1 tests below.
        for c in "origin".chars() {
            assert_eq!(press(&mut app, KeyCode::Char(c)), Action::None);
        }
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(app.overlay.editor.is_none());
        assert_eq!(
            app.overlay.drafts.get("auto_push_remote"),
            Some(&SettingValue::Str("origin".into()))
        );
    }

    /// The unsaved-changes dialog follows the pointer (T146.1): a move onto
    /// one of the three choice rows moves the selection highlight there
    /// without confirming it, and a move inside the dialog that misses every
    /// row -- the blank padding below the choices -- or over the list rect
    /// behind it, or outside the dialog, leaves the selection alone.
    #[test]
    fn hovering_the_confirm_dialog_follows_the_pointer() {
        let (mut app, list, body) = confirm_app();
        for row in 0..3 {
            assert_eq!(
                app.on_mouse(mouse(
                    MouseEventKind::Moved,
                    body.x + 2,
                    body.y + row as u16
                )),
                Action::None
            );
            assert_eq!(app.overlay.confirm_selected, row);
            assert!(app.confirm_open());
            assert_eq!(
                app.overlay.drafts.get("builder_model"),
                Some(&SettingValue::Str("opus".into()))
            );
        }

        // The misses leave the selection on the last hovered row: the blank
        // body padding below the choices, the list rect behind the dialog and
        // the shell outside.
        for (column, row) in [
            (body.x + 2, body.y + 3),
            (body.x + 2, body.y + 5),
            (body.x + body.width, body.y),
            (list.x + 2, list.y + 3),
            (0, 0),
        ] {
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Moved, column, row)),
                Action::None
            );
            assert_eq!(app.overlay.confirm_selected, 2);
            assert!(app.confirm_open());
        }
    }

    /// A hover picks the row the Enter key then confirms (T146.1): the dialog
    /// runs its Enter dispatch on the hovered row, exactly the key path.
    #[test]
    fn enter_after_a_hover_confirms_the_hovered_choice() {
        // Hovering Discard (row 1) and pressing Enter discards and closes.
        let (mut app, _list, body) = confirm_app();
        app.on_mouse(mouse(MouseEventKind::Moved, body.x + 2, body.y + 1));
        assert_eq!(app.overlay.confirm_selected, 1);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::CloseSettings);
        assert!(!app.confirm_open());
        assert!(!app.settings_open());
        assert!(app.overlay.drafts.is_empty());

        // Hovering Cancel (row 2) and pressing Enter returns to the overlay
        // with the dialog closed and the drafts intact.
        let (mut app, _list, body) = confirm_app();
        app.on_mouse(mouse(MouseEventKind::Moved, body.x + 2, body.y + 2));
        assert_eq!(app.overlay.confirm_selected, 2);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(!app.confirm_open());
        assert!(app.settings_open());
        assert_eq!(
            app.overlay.drafts.get("builder_model"),
            Some(&SettingValue::Str("opus".into()))
        );
    }

    /// A left click inside a choice row's rect runs exactly that row's Enter
    /// key (T146.1): Save asks the driver to apply the drafts, Discard throws
    /// them away and closes, Cancel returns to the overlay -- and a click in
    /// the padding between the rows or outside the dialog does nothing.
    #[test]
    fn a_click_on_a_confirm_choice_row_runs_its_enter() {
        // Save (row 0): the overlay stays open for the driver's
        // apply-and-persist flow, with the drafts still pending.
        let (mut app, _list, body) = confirm_app();
        assert_eq!(
            app.on_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                body.x + 2,
                body.y
            )),
            Action::SaveSettings
        );
        assert!(!app.confirm_open());
        assert!(app.settings_open());
        assert_eq!(
            app.overlay.drafts.get("builder_model"),
            Some(&SettingValue::Str("opus".into()))
        );
        assert_eq!(
            app.overlay.pending(),
            vec![(
                Schema::Daemon,
                "builder_model".to_string(),
                SettingValue::Str("opus".into())
            )]
        );

        // Discard (row 1): the drafts are thrown away and the overlay closes.
        let (mut app, _list, body) = confirm_app();
        assert_eq!(
            app.on_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                body.x + 2,
                body.y + 1
            )),
            Action::CloseSettings
        );
        assert!(!app.confirm_open());
        assert!(!app.settings_open());
        assert!(app.overlay.drafts.is_empty());

        // Cancel (row 2): only the dialog closes; the overlay and the drafts
        // stay as they were.
        let (mut app, _list, body) = confirm_app();
        assert_eq!(
            app.on_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                body.x + 2,
                body.y + 2
            )),
            Action::None
        );
        assert!(!app.confirm_open());
        assert!(app.settings_open());
        assert_eq!(
            app.overlay.drafts.get("builder_model"),
            Some(&SettingValue::Str("opus".into()))
        );

        // The misses do nothing: the padding below the choices and the shell
        // outside the dialog leave the dialog open with the drafts intact.
        // The outside point sits off row 0, where the zero footer rect's
        // phantom button rects would otherwise catch the click.
        let (mut app, _list, body) = confirm_app();
        for (column, row) in [(body.x + 2, body.y + 3), (body.x + 2, body.y + 5), (0, 10)] {
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row)),
                Action::None
            );
            assert!(app.confirm_open());
            assert_eq!(app.overlay.confirm_selected, 0);
            assert_eq!(
                app.overlay.drafts.get("builder_model"),
                Some(&SettingValue::Str("opus".into()))
            );
        }
    }

    /// The dialog's keys are unchanged (T146.1): j, k and the arrows move the
    /// selection while it is open, Esc closes only the dialog with the drafts
    /// intact -- and with the dialog closed, a move over the recorded choice
    /// rows' coordinates goes through the overlay's mouse path, misses the
    /// list rect and touches neither the list selection nor the dialog's.
    #[test]
    fn the_confirm_dialog_keys_stay_unchanged() {
        let (mut app, _list, body) = confirm_app();
        assert_eq!(app.overlay.confirm_selected, 0);
        assert_eq!(press(&mut app, KeyCode::Char('k')), Action::None);
        assert_eq!(app.overlay.confirm_selected, 0);
        assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        assert_eq!(app.overlay.confirm_selected, 1);
        assert_eq!(press(&mut app, KeyCode::Char('j')), Action::None);
        assert_eq!(app.overlay.confirm_selected, 2);
        assert_eq!(press(&mut app, KeyCode::Up), Action::None);
        assert_eq!(app.overlay.confirm_selected, 1);
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.confirm_open());
        assert!(app.settings_open());
        assert_eq!(
            app.overlay.drafts.get("builder_model"),
            Some(&SettingValue::Str("opus".into()))
        );

        // With the dialog closed, the same coordinates go through the
        // overlay's list hover and miss: the recorded choice-rows area lies
        // outside the list rect, so the focus and the dialog's selection
        // stay put.
        let focus = app.overlay.focus;
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Moved, body.x + 2, body.y + 1)),
            Action::None
        );
        assert_eq!(app.overlay.focus, focus);
        assert_eq!(app.overlay.confirm_selected, 1);
    }
}
