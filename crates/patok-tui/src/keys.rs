//! Key input (finding 19, the rest, in
//! docs/private/structure-review-followup.md): the main view's key handler
//! and the quit and run-mode helpers behind it, split out of `app`. The open
//! modal stack swallows every key first; the modals' own key handling lives
//! in `modal`.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use patok_core::event::Phase;

use crate::app::{Action, App, RESTART_PENDING, SOFT_STOP_PENDING, StopButtons, TaskChange};
use crate::modal::{Modal, ModalLayer};
use crate::view::FrameFocus;

/// Shift+letter from terminals that report the base key (kitty without
/// alternate keys, some modifyOtherKeys setups) arrives as the lowercase
/// char plus SHIFT; every text input and shortcut wants the char the user
/// typed, so it becomes the uppercase char. Ctrl and Alt chords keep their
/// base key, and chars without a single-char uppercase form pass through.
fn shifted_char(key: KeyEvent) -> KeyEvent {
    let KeyCode::Char(c) = key.code else {
        return key;
    };
    if !key.modifiers.contains(KeyModifiers::SHIFT)
        || key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        || !c.is_lowercase()
    {
        return key;
    }
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) => KeyEvent {
            code: KeyCode::Char(u),
            ..key
        },
        _ => key,
    }
}

impl App {
    /// The main view's key handler, wrapped (T20.3) so the focus reconcile
    /// runs after every path, the early returns included: a key that clears
    /// the message (Enter) returns a focused message frame's focus.
    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        let action = self.dispatch_key(key);
        self.settle_focus();
        action
    }

    /// Whether the stop-family state on screen is a pending soft stop
    /// (T20.6, D23.1): its button bar shows `Esc resume` and `q interrupt`,
    /// and the main view stays navigable -- scrolling, the task cursor, add
    /// (T27.1), edit, delete (T27.2), move/indent and settings behave as
    /// during a normal run. A NOW interrupt, the idle quit and an engine
    /// restart have other `stop_buttons` (or none) and keep swallowing every
    /// key but their own.
    pub(crate) fn soft_stop_shown(&self) -> bool {
        self.run.stop_buttons == Some(StopButtons::SoftStop)
    }

    fn dispatch_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        // T23.2: a key press drops the layout hold a mouse press stored, so
        // the next render lays the frames out by the real focus again.
        self.release_layout_hold();
        // Runs before the terminal, modal and main-view dispatch, so every
        // text field and shortcut sees the same char.
        let key = shifted_char(key);
        self.run.new_tasks.clear();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // The embedded terminal takes every key first: Ctrl+C belongs to its
        // child, Ctrl+] closes it and Ctrl+\ minimizes it (T26.1).
        if self.modals.top() == Some(Modal::Terminal) {
            return self.terminal_key(key);
        }
        // Ctrl+C detaches from anywhere else, overlay and dialog included.
        if key.code == KeyCode::Char('c') && ctrl {
            return Action::Detach;
        }
        // The open modal swallows every other key, so nothing underneath
        // reacts -- no restart, no navigation, no second build. The top of
        // the modal stack is the one modal that wins; the mouse dispatch and
        // the render order read the same stack (finding 20). Ctrl+C above
        // still detaches, the same convention as before.
        if let Some(modal) = self.modals.top() {
            return modal.on_key(self, key, ctrl);
        }
        match key.code {
            // The task list's delete key (T4.2): only the focused Tasks frame deletes, and a
            // pending soft stop deletes too (T27.2) -- its button bar no longer binds `d` to
            // detach, which lives in the m menu, so the key overlaps nothing there.
            // It opens the delete confirmation (T7.2); the dialog's Enter deletes.
            KeyCode::Char('d')
                if !ctrl
                    && self.focus == FrameFocus::Tasks
                    && (!self.run.stopping || self.soft_stop_shown()) =>
            {
                self.delete_selected_task()
            }
            // A pending soft stop with another frame focused: `d` does
            // nothing (T27.2) -- detach is in the m menu. A NOW interrupt,
            // the idle quit and a restart keep `d` as detach below.
            KeyCode::Char('d') if !ctrl && self.soft_stop_shown() => Action::None,
            KeyCode::Char('d') => Action::Detach,
            // The theme picker's key (T43.1): it opens from any state except
            // while another modal has the keyboard (the guards above), and it
            // sits above even a pending soft stop, whose q/Esc keys work
            // again once the picker closes. Opening a window keeps the
            // message (SPEC section 14, T20.5) -- this and the other
            // window-opening arms below no longer clear it.
            KeyCode::Char('t') if !ctrl => {
                self.open_theme();
                Action::None
            }
            // The m menu's key: it opens from any engine state except while
            // another modal has the keyboard (the guards above), so the
            // status bar's secondary hints (settings, theme, detach, quit and
            // the running Esc stop dialog) live behind one chip instead.
            KeyCode::Char('m') if !ctrl => {
                self.open_menu();
                Action::None
            }
            // The interactive picker's key (T2.1): Shift+i (`shifted_char`
            // turns a kitty `i`+SHIFT into `I` on every terminal); like `m`
            // it opens from any engine state, a pending soft stop included,
            // so it sits above the stopping guard.
            KeyCode::Char('I') if !ctrl => {
                self.open_interactive();
                Action::None
            }
            // S-Tab flips the run mode between `sprint` and `continuous`
            // (T60.1): the new value goes through the settings-change flow, so
            // the status line's chip follows as soon as the engine reports it, while
            // an already running loop keeps its snapshot. Sits above the plain
            // Tab arm so a shifted Tab never switches the frame focus.
            KeyCode::BackTab => self.flip_run_mode(),
            // Kitty-enhanced terminals report Shift plus Tab as a Tab with the
            // SHIFT modifier instead of BackTab; both encode the same key.
            KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => self.flip_run_mode(),
            // Tab cycles the frame focus (SPEC section 14, T20.3): output, tasks and --
            // while a message is visible -- the message frame; without a message
            // it stays the two-way output/tasks switch. The layout resizes
            // around it. `set_focus` records the frame the focus returns to
            // when a focused message frame disappears.
            KeyCode::Tab => {
                let next = match self.focus {
                    FrameFocus::Output => FrameFocus::Tasks,
                    FrameFocus::Tasks if self.status.is_some() => FrameFocus::Message,
                    FrameFocus::Tasks => FrameFocus::Output,
                    FrameFocus::Message => FrameFocus::Output,
                };
                self.set_focus(next);
                Action::None
            }
            // Left and Right switch agent tabs while the output frame is focused.
            KeyCode::Left | KeyCode::Right if self.focus == FrameFocus::Output => {
                if let Some(tabs) = &mut self.run.tabs {
                    tabs.step(if key.code == KeyCode::Left { -1 } else { 1 });
                    self.scroll = 0;
                }
                Action::None
            }
            // The task reader's key (SPEC section 13, T18.1): Space on the
            // focused task list opens the reader on the selected task. It
            // sits above the stop-family guard because reading changes
            // nothing, so it works in every stop state, a pending soft stop
            // included.
            KeyCode::Char(' ') if !ctrl && self.focus == FrameFocus::Tasks => self.open_reader(),
            // The stop-family guard (T20.6, D23.1): a NOW interrupt, the
            // idle quit and an engine restart swallow every key but their
            // own. A pending soft stop keeps the main view navigable -- it
            // claims only `q` (interrupt), Esc (cancel), Enter and `r`;
            // every other key, `a` (add task, T27.1) included, falls through
            // to the normal arms below, the done and running refusals
            // included.
            _ if self.run.stopping
                && (!self.soft_stop_shown()
                    || matches!(
                        key.code,
                        KeyCode::Char('q' | 'r') | KeyCode::Esc | KeyCode::Enter
                    )) =>
            {
                match key.code {
                    // A second q interrupts: the current task is cancelled and the
                    // loop stops, but the app keeps running. The soft-stop
                    // buttons' state is over with the pending stop (T20.6).
                    KeyCode::Char('q') => {
                        self.run.stop_buttons = None;
                        Action::Interrupt
                    }
                    // Esc cancels a pending soft stop: the loop continues with the
                    // next task once the running one finishes.
                    KeyCode::Esc => {
                        self.run.stopping = false;
                        self.run.stop_buttons = None;
                        self.status = Some("Soft stop cancelled -- the build continues.".into());
                        Action::CancelSoftStop
                    }
                    _ => Action::None,
                }
            }
            KeyCode::Char('q') => self.quit_action(),
            KeyCode::Char('r') if self.version_mismatch => {
                self.run.stopping = true;
                // T20.6: the restart's detach button shows while the restart
                // lasts; the message says only what is happening.
                self.run.stop_buttons = Some(StopButtons::Restart);
                self.status = Some(RESTART_PENDING.into());
                Action::Restart
            }
            // Esc while a build, planner or discovery run is active opens
            // the stop dialog (T46.1, the key the `s` of T20.1 used to be,
            // extended to these runs in T142.1); the m menu's stop entry
            // keeps its build-only scope. The stopping guard above keeps a
            // pending soft stop's Esc.
            KeyCode::Esc
                if self.run.phase == Phase::Running
                    || self.run.planning
                    || self.run.discovering =>
            {
                self.open_stop();
                Action::None
            }
            // The add-task dialog's key (T74.1): it belongs to the task list
            // frame, so only that frame's focused state opens the dialog; the
            // agent output frame ignores it and the key falls through to the
            // no-op arm below, leaving the status line untouched.
            KeyCode::Char('a') if self.focus == FrameFocus::Tasks => self.open_dialog(),
            // The edit key (T4.3): opens the input dialog prefilled with the
            // selected pending task's description.
            KeyCode::Char('e') if !ctrl && self.focus == FrameFocus::Tasks => {
                self.edit_selected_task()
            }
            // Enter is the primary action while the engine is idle (T46.1):
            // it starts the build loop while pending tasks remain, bootstraps
            // the queue in NeedsQueue (T5.5) and runs a discovery round otherwise.
            KeyCode::Enter if !ctrl => self.enter_key(),
            KeyCode::Char('?') if !ctrl => {
                self.open_settings();
                Action::None
            }
            // The task cursor's keys (T4.1): the focused task list moves its
            // selection; the output frame keeps scrolling with them below.
            KeyCode::Up | KeyCode::Char('k') if self.focus == FrameFocus::Tasks => {
                self.move_task_cursor(-1)
            }
            KeyCode::Down | KeyCode::Char('j') if self.focus == FrameFocus::Tasks => {
                self.move_task_cursor(1)
            }
            // The task edit keys (T4.2): Shift+k/j swap the selected task with its
            // neighbour, Shift+l/h indent and outdent it.
            KeyCode::Char('K') if !ctrl && self.focus == FrameFocus::Tasks => {
                self.change_selected_task(TaskChange::MoveUp)
            }
            KeyCode::Char('J') if !ctrl && self.focus == FrameFocus::Tasks => {
                self.change_selected_task(TaskChange::MoveDown)
            }
            KeyCode::Char('L') if !ctrl && self.focus == FrameFocus::Tasks => {
                self.change_selected_task(TaskChange::Indent)
            }
            KeyCode::Char('H') if !ctrl && self.focus == FrameFocus::Tasks => {
                self.change_selected_task(TaskChange::Outdent)
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(-1),
            KeyCode::PageUp => self.scroll_by(10),
            KeyCode::PageDown => self.scroll_by(-10),
            KeyCode::End => {
                self.scroll = 0;
                Action::None
            }
            _ => Action::None,
        }
    }

    /// The quit action (the `q` key and the m menu's Quit entry, one shared
    /// path): while a run is active the first press soft-stops the build loop
    /// -- the current task finishes, no further task starts, and the app
    /// keeps running; Esc cancels the stop and a second press interrupts.
    /// Idle, nothing needs winding down, so it stops the app directly. A
    /// press while a soft stop is already pending interrupts instead; the
    /// main match's stopping guard reaches the `q` key before this helper,
    /// so that branch serves the menu's path, where no guard runs first.
    pub(crate) fn quit_action(&mut self) -> Action {
        if self.run.stopping {
            // The menu's path into the second q: the pending stop's buttons
            // are over with it (T20.6).
            self.run.stop_buttons = None;
            return Action::Interrupt;
        }
        self.run.stopping = true;
        if self.run.phase == Phase::Running || self.run.planning || self.run.discovering {
            // T20.6: the soft-stop buttons show while the stop is pending.
            self.run.stop_buttons = Some(StopButtons::SoftStop);
            self.status = Some(SOFT_STOP_PENDING.into());
            Action::Quit
        } else {
            self.status = Some("Stopping the engine...".into());
            Action::Interrupt
        }
    }

    /// Flips the run mode to its other value (S-Tab, T60.1): the newly selected
    /// mode is named in the status bar and carried by the returned action, which
    /// the driver sends through the settings-change flow. The chip follows the
    /// engine-reported readout, so it updates once the change applies; a running
    /// loop keeps its snapshot until its next unit of work.
    fn flip_run_mode(&mut self) -> Action {
        // An overridden run mode is read-only: a change would be saved below the
        // override and never take effect.
        if let Some(source) = self.override_source(crate::overlay::Schema::Daemon, "run_mode") {
            self.status = Some(format!("Run mode is set by {source}."));
            return Action::None;
        }
        let mode = if self.run_mode() == "sprint" {
            "continuous"
        } else {
            "sprint"
        };
        self.status = Some(format!("Run mode switched to {mode}."));
        Action::SetRunMode(mode.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::DialogKind;

    use std::collections::BTreeMap;

    use patok_core::event::Snapshot;
    use patok_core::pipeline::PipelineState;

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

    fn ev(c: char, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), modifiers)
    }

    #[test]
    fn shifted_char_normalization() {
        let shifted = |c, m| shifted_char(ev(c, m)).code;
        assert_eq!(shifted('a', KeyModifiers::SHIFT), KeyCode::Char('A'));
        assert_eq!(shifted('A', KeyModifiers::SHIFT), KeyCode::Char('A'));
        assert_eq!(shifted('!', KeyModifiers::SHIFT), KeyCode::Char('!'));
        assert_eq!(shifted('a', KeyModifiers::NONE), KeyCode::Char('a'));
        let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        assert_eq!(shifted('a', ctrl_shift), KeyCode::Char('a'));
        let alt_shift = KeyModifiers::ALT | KeyModifiers::SHIFT;
        assert_eq!(shifted('a', alt_shift), KeyCode::Char('a'));
        assert_eq!(shifted('ß', KeyModifiers::SHIFT), KeyCode::Char('ß'));
        assert_eq!(shifted('é', KeyModifiers::SHIFT), KeyCode::Char('É'));
    }

    #[test]
    fn unshifted_j_k_still_scroll() {
        let mut app = app();
        app.focus = FrameFocus::Output;
        app.layout.max_scroll.set(10);
        app.on_key(ev('k', KeyModifiers::NONE));
        assert_eq!(app.scroll, 1);
        app.on_key(ev('j', KeyModifiers::NONE));
        assert_eq!(app.scroll, 0);
    }

    fn tasks_app() -> App {
        let mut app = app();
        app.run.tasks =
            patok_core::task::parse("- [x] T1.1: a\n- [ ] T1.2: b\n- [ ] T2.1: c\n- [ ] T2.2: d\n");
        app.focus = FrameFocus::Tasks;
        app.task_cursor = Some(2);
        app
    }

    fn change(change: TaskChange) -> Action {
        Action::ChangeTask {
            id: "T2.1".into(),
            change,
        }
    }

    /// An app with a pending soft stop (D23.1): a running task, then `q`.
    fn pending_stop_app() -> App {
        let mut app = tasks_app();
        app.run.phase = Phase::Running;
        app.run.current_task = Some("T1.2".into());
        assert_eq!(app.on_key(ev('q', KeyModifiers::NONE)), Action::Quit);
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
        app
    }

    #[test]
    fn tasks_focus_binds_the_edit_keys() {
        let mut app = tasks_app();
        assert_eq!(app.on_key(ev('d', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(crate::modal::Modal::Delete));
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            change(TaskChange::Remove)
        );
        assert_eq!(app.modals.top(), None);
        assert_eq!(
            app.on_key(ev('k', KeyModifiers::SHIFT)),
            change(TaskChange::MoveUp)
        );
        assert_eq!(
            app.on_key(ev('K', KeyModifiers::NONE)),
            change(TaskChange::MoveUp)
        );
        assert_eq!(
            app.on_key(ev('J', KeyModifiers::SHIFT)),
            change(TaskChange::MoveDown)
        );
        assert_eq!(
            app.on_key(ev('L', KeyModifiers::NONE)),
            change(TaskChange::Indent)
        );
        assert_eq!(
            app.on_key(ev('H', KeyModifiers::NONE)),
            change(TaskChange::Outdent)
        );
    }

    #[test]
    fn output_focus_keeps_detach_and_ignores_the_edit_keys() {
        let mut app = tasks_app();
        app.focus = FrameFocus::Output;
        assert_eq!(app.on_key(ev('d', KeyModifiers::NONE)), Action::Detach);
        for c in ['K', 'J', 'L', 'H', 'e'] {
            assert_eq!(app.on_key(ev(c, KeyModifiers::NONE)), Action::None);
        }
        assert!(!app.dialog_open());
    }

    #[test]
    fn e_opens_the_edit_dialog_prefilled() {
        let mut app = tasks_app();
        assert_eq!(app.on_key(ev('e', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Dialog));
        assert_eq!(app.dialog.kind, DialogKind::Edit);
        assert_eq!(app.dialog.edit_id, "T2.1");
        assert_eq!(app.dialog.editor.text(), "c");
        assert_eq!(app.dialog.editor.cursor(), 1);
    }

    #[test]
    fn e_refuses_done_and_running_rows() {
        let mut app = tasks_app();
        app.task_cursor = Some(0);
        assert_eq!(app.on_key(ev('e', KeyModifiers::NONE)), Action::None);
        assert!(!app.dialog_open());
        assert_eq!(
            app.status.as_deref(),
            Some("Task T1.1 is completed and cannot be edited.")
        );
        app.run.current_task = Some("T2.1".into());
        app.task_cursor = Some(2);
        assert_eq!(app.on_key(ev('e', KeyModifiers::NONE)), Action::None);
        assert!(!app.dialog_open());
        assert_eq!(
            app.status.as_deref(),
            Some("Task T2.1 is in progress and cannot be edited.")
        );
    }

    #[test]
    fn edit_dialog_parks_and_restores_the_draft() {
        let mut app = tasks_app();
        app.dialog.editor.insert("draft");
        app.on_key(ev('e', KeyModifiers::NONE));
        assert_eq!(app.dialog.editor.text(), "c");
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "draft");

        app.on_key(ev('e', KeyModifiers::NONE));
        app.on_key(ev('x', KeyModifiers::NONE));
        app.on_task_edited();
        assert!(!app.dialog_open());
        assert_eq!(app.focus, FrameFocus::Tasks);
        assert_eq!(app.dialog.editor.text(), "draft");
    }

    #[test]
    fn edit_submit_returns_the_trimmed_edit_action() {
        let mut app = tasks_app();
        app.on_key(ev('e', KeyModifiers::NONE));
        app.on_key(ev('u', KeyModifiers::CONTROL));
        for c in " new ".chars() {
            app.on_key(ev(c, KeyModifiers::NONE));
        }
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::EditTask {
                id: "T2.1".into(),
                description: "new".into()
            }
        );
        app.on_key(ev('u', KeyModifiers::CONTROL));
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::None
        );
        assert_eq!(
            app.dialog.status.as_deref(),
            Some("Nothing to save -- type the task description first.")
        );
    }

    /// A stop state without its buttons (a NOW interrupt or an idle quit:
    /// `stopping` set, no `stop_buttons`) keeps `d` as detach, and Ctrl+D
    /// detaches from anywhere.
    #[test]
    fn a_stop_state_without_buttons_keeps_detach_and_ctrl() {
        let mut app = tasks_app();
        assert_eq!(app.on_key(ev('d', KeyModifiers::CONTROL)), Action::Detach);
        app.run.stopping = true;
        assert_eq!(app.on_key(ev('d', KeyModifiers::NONE)), Action::Detach);
        assert_eq!(app.on_key(ev('K', KeyModifiers::NONE)), Action::None);
    }

    /// T27.2: during a pending soft stop `d` deletes with the task list
    /// focused -- the done and running refusals apply unchanged -- and does
    /// nothing with another frame focused; Ctrl+D still detaches.
    #[test]
    fn pending_soft_stop_lets_d_delete_a_task() {
        let mut app = pending_stop_app();
        // A pending row opens the delete confirmation.
        assert_eq!(app.on_key(ev('d', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Delete));
        assert_eq!(app.delete.id, "T2.1");
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.modals.top(), None);
        // The done and running refusals apply as during a normal run.
        app.task_cursor = Some(0);
        assert_eq!(app.on_key(ev('d', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), None);
        assert_eq!(
            app.status.as_deref(),
            Some("Task T1.1 is completed and cannot be removed.")
        );
        app.task_cursor = Some(1);
        assert_eq!(app.on_key(ev('d', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), None);
        assert_eq!(
            app.status.as_deref(),
            Some("Task T1.2 is in progress and cannot be removed.")
        );
        // Another frame focused: `d` does nothing instead of detaching.
        app.focus = FrameFocus::Output;
        assert_eq!(app.on_key(ev('d', KeyModifiers::NONE)), Action::None);
        // Ctrl+D detaches from anywhere, a pending soft stop included.
        assert_eq!(app.on_key(ev('d', KeyModifiers::CONTROL)), Action::Detach);
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    }

    #[test]
    fn done_and_running_rows_are_refused_with_a_status() {
        let mut app = tasks_app();
        app.task_cursor = Some(0);
        assert_eq!(app.on_key(ev('d', KeyModifiers::NONE)), Action::None);
        assert!(app.status.as_deref().unwrap().contains("completed"));
        app.status = None;
        app.task_cursor = Some(1);
        app.run.current_task = Some("T1.2".into());
        assert_eq!(app.on_key(ev('H', KeyModifiers::NONE)), Action::None);
        assert!(app.status.as_deref().unwrap().contains("in progress"));
    }

    #[test]
    fn shift_letters_do_not_trigger_lowercase_shortcuts() {
        let mut app = app();
        app.focus = FrameFocus::Output;
        app.layout.max_scroll.set(10);
        app.on_key(ev('k', KeyModifiers::SHIFT));
        assert_eq!(app.scroll, 0);
        app.on_key(ev('j', KeyModifiers::SHIFT));
        assert_eq!(app.scroll, 0);
        assert_eq!(app.on_key(ev('q', KeyModifiers::SHIFT)), Action::None);
        assert!(!app.run.stopping);
        app.focus = FrameFocus::Tasks;
        app.on_key(ev('a', KeyModifiers::SHIFT));
        assert!(app.modals.is_empty());
        app.on_key(ev('i', KeyModifiers::SHIFT));
        assert_ne!(app.modals.top(), Some(Modal::Dialog));
    }

    #[test]
    fn space_opens_the_reader_on_the_focused_task_list() {
        let mut app = tasks_app();
        assert_eq!(app.on_key(ev(' ', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Reader));
        assert_eq!(app.reader.index, 2, "the reader opens on the selected task");
        // Esc closes again, leaving the cursor on the shown task.
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Action::None
        );
        assert_eq!(app.modals.top(), None);
        assert_eq!(app.task_cursor, Some(2));
        assert_eq!(app.focus, FrameFocus::Tasks);
        // Enter keeps its own meaning and opens no reader.
        let mut app = tasks_app();
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::StartBuild
        );
        assert_eq!(app.modals.top(), None);
    }

    #[test]
    fn space_does_nothing_with_the_output_focused_or_an_empty_list() {
        let mut app = tasks_app();
        app.focus = FrameFocus::Output;
        assert_eq!(app.on_key(ev(' ', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), None);
        let mut empty = self::app();
        empty.focus = FrameFocus::Tasks;
        assert_eq!(empty.on_key(ev(' ', KeyModifiers::NONE)), Action::None);
        assert_eq!(empty.modals.top(), None);
        // Ctrl+Space is not the reader's key either.
        let mut app = tasks_app();
        assert_eq!(app.on_key(ev(' ', KeyModifiers::CONTROL)), Action::None);
        assert_eq!(app.modals.top(), None);
    }

    #[test]
    fn space_opens_the_reader_during_a_pending_soft_stop() {
        let mut app = tasks_app();
        app.run.stopping = true;
        assert_eq!(app.on_key(ev(' ', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Reader));
    }

    #[test]
    fn pending_soft_stop_keeps_the_task_cursor_keys() {
        let mut app = pending_stop_app();
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Action::None
        );
        assert_eq!(app.task_cursor, Some(3));
        assert_eq!(app.on_key(ev('j', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.task_cursor, Some(3), "clamped at the last row");
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Action::None
        );
        assert_eq!(app.task_cursor, Some(2));
        assert_eq!(app.on_key(ev('k', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.task_cursor, Some(1));
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    }

    #[test]
    fn pending_soft_stop_keeps_output_scrolling() {
        let mut app = pending_stop_app();
        app.focus = FrameFocus::Output;
        app.layout.max_scroll.set(20);
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)),
            Action::None
        );
        assert_eq!(app.scroll, 1);
        app.on_key(ev('k', KeyModifiers::NONE));
        assert_eq!(app.scroll, 2);
        app.on_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(app.scroll, 12);
        app.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        assert_eq!(app.scroll, 2);
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.scroll, 1);
        app.on_key(ev('j', KeyModifiers::NONE));
        assert_eq!(app.scroll, 0);
        app.on_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(app.scroll, 10);
        app.on_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(app.scroll, 0);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    }

    #[test]
    fn pending_soft_stop_keeps_edit_with_its_refusals() {
        let mut app = pending_stop_app();
        assert_eq!(app.on_key(ev('e', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Dialog));
        assert_eq!(app.dialog.kind, DialogKind::Edit);
        assert_eq!(app.dialog.edit_id, "T2.1");
        // Esc closes the dialog again.
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.modals.top(), None);
        // The done and running refusals apply as during a normal run.
        app.task_cursor = Some(0);
        app.on_key(ev('e', KeyModifiers::NONE));
        assert!(!app.dialog_open());
        assert_eq!(
            app.status.as_deref(),
            Some("Task T1.1 is completed and cannot be edited.")
        );
        app.task_cursor = Some(1);
        app.on_key(ev('e', KeyModifiers::NONE));
        assert!(!app.dialog_open());
        assert_eq!(
            app.status.as_deref(),
            Some("Task T1.2 is in progress and cannot be edited.")
        );
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    }

    #[test]
    fn pending_soft_stop_keeps_move_indent_and_settings() {
        let mut app = pending_stop_app();
        assert_eq!(
            app.on_key(ev('k', KeyModifiers::SHIFT)),
            change(TaskChange::MoveUp)
        );
        assert_eq!(
            app.on_key(ev('j', KeyModifiers::SHIFT)),
            change(TaskChange::MoveDown)
        );
        assert_eq!(
            app.on_key(ev('l', KeyModifiers::SHIFT)),
            change(TaskChange::Indent)
        );
        assert_eq!(
            app.on_key(ev('h', KeyModifiers::SHIFT)),
            change(TaskChange::Outdent)
        );
        assert_eq!(app.on_key(ev('?', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Overlay));
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    }

    #[test]
    fn pending_soft_stop_keeps_enter_and_r_inert() {
        let mut app = pending_stop_app();
        app.version_mismatch = true;
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::None
        );
        assert_eq!(app.on_key(ev('r', KeyModifiers::NONE)), Action::None);
        assert!(app.modals.is_empty());
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    }

    /// T27.1: `a` with the task list focused opens the add dialog during a
    /// pending soft stop, exactly as during a running build, and the submit
    /// is a plain add. The agent checkbox stays disabled while the stop is
    /// pending -- even once the phase stops reading Running just before the
    /// stop completes, because the engine's `check_start` rejects
    /// `SubmitTasks` while any stop is pending.
    #[test]
    fn pending_soft_stop_lets_a_add_a_task() {
        let mut app = pending_stop_app();
        assert_eq!(app.on_key(ev('a', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Dialog));
        assert_eq!(app.dialog.kind, DialogKind::Add);
        for c in "new task".chars() {
            app.on_key(ev(c, KeyModifiers::NONE));
        }
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::InjectTask("new task".into())
        );
        // The phase no longer reads Running, but the stop is still pending:
        // a checked "Use agent to add" box must not produce a `SubmitTasks`
        // the engine would reject.
        let mut app = pending_stop_app();
        app.run.phase = Phase::Startup;
        app.on_key(ev('a', KeyModifiers::NONE));
        assert_eq!(app.modals.top(), Some(Modal::Dialog));
        app.dialog.use_agent = true;
        app.dialog.editor.insert_paste("agent task");
        assert!(!app.agent_available());
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Action::InjectTask("agent task".into())
        );
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    }

    #[test]
    fn attached_shell_pending_soft_stop_keeps_navigation() {
        let mut app = tasks_app();
        app.run.phase = Phase::Running;
        app.soft_stop_changed(true);
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Action::None
        );
        assert_eq!(app.task_cursor, Some(3));
        assert_eq!(app.on_key(ev('e', KeyModifiers::NONE)), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Dialog));
        assert_eq!(app.dialog.kind, DialogKind::Edit);
        assert_eq!(app.dialog.edit_id, "T2.2");
    }

    #[test]
    fn restart_still_swallows_the_navigation_keys() {
        let mut app = tasks_app();
        app.run.phase = Phase::Running;
        app.version_mismatch = true;
        assert_eq!(app.on_key(ev('r', KeyModifiers::NONE)), Action::Restart);
        assert_eq!(app.run.stop_buttons, Some(StopButtons::Restart));
        app.layout.max_scroll.set(20);
        let cursor = app.task_cursor;
        for key in [
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            ev('e', KeyModifiers::NONE),
            ev('k', KeyModifiers::SHIFT),
            ev('?', KeyModifiers::NONE),
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        ] {
            assert_eq!(app.on_key(key), Action::None);
        }
        assert_eq!(app.task_cursor, cursor);
        assert_eq!(app.scroll, 0);
        assert!(app.modals.is_empty());
        assert_eq!(app.run.stop_buttons, Some(StopButtons::Restart));
    }

    #[test]
    fn now_interrupt_and_idle_quit_still_swallow_the_navigation_keys() {
        let swallowed = [
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            ev('e', KeyModifiers::NONE),
            ev('k', KeyModifiers::SHIFT),
            ev('?', KeyModifiers::NONE),
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        ];
        // A second q turns the pending soft stop into a NOW interrupt.
        let mut app = pending_stop_app();
        assert_eq!(app.on_key(ev('q', KeyModifiers::NONE)), Action::Interrupt);
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, None);
        let cursor = app.task_cursor;
        app.layout.max_scroll.set(20);
        for key in swallowed {
            assert_eq!(app.on_key(key), Action::None);
        }
        assert_eq!(app.task_cursor, cursor);
        assert_eq!(app.scroll, 0);
        assert!(app.modals.is_empty());

        // The idle quit (q while the engine is idle) swallows them too.
        let mut idle = tasks_app();
        assert_eq!(idle.on_key(ev('q', KeyModifiers::NONE)), Action::Interrupt);
        assert!(idle.run.stopping);
        assert_eq!(idle.run.stop_buttons, None);
        let cursor = idle.task_cursor;
        idle.layout.max_scroll.set(20);
        for key in swallowed {
            assert_eq!(idle.on_key(key), Action::None);
        }
        assert_eq!(idle.task_cursor, cursor);
        assert_eq!(idle.scroll, 0);
        assert!(idle.modals.is_empty());
    }
}
