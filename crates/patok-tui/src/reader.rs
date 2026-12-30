//! The task reader popup (SPEC section 13, T18.1): Space on the focused
//! task list opens a fixed-size modal showing one task's full text,
//! word-wrapped and scrollable, with previous/next task navigation and an
//! edit shortcut for pending tasks. The reader stays on its task while the
//! list changes underneath ([`follow_task`]) and closes when that task is
//! removed. The popup's rendering lives in [`crate::ui::reader`].

use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use patok_core::task::Task;
use ratatui::layout::Rect;

use crate::app::{Action, App};
use crate::hit::{close_clicked, footer_button_code};
use crate::modal::{Modal, ModalLayer};
use crate::view::FrameFocus;

/// The task reader's state (SPEC section 13): the shown task's index into
/// `run.tasks`, the scroll position and the rects the mouse hit-testing
/// reads. Whether the reader is open lives on the modal stack. The scroll,
/// page and rect cells are written at every render through `&App`, like the
/// other modals' state.
#[derive(Default)]
pub(crate) struct ReaderState {
    /// The shown task's index into `run.tasks`; kept on the same task by
    /// [`follow_task`] while the list changes.
    pub(crate) index: usize,
    /// The first visible wrapped line.
    pub(crate) scroll: Cell<usize>,
    /// The largest useful scroll, set at every render.
    pub(crate) max_scroll: Cell<usize>,
    /// The page size (the body's height), set at every render.
    pub(crate) page: Cell<usize>,
    /// The body rect at the last render.
    pub(crate) body: Cell<Rect>,
    /// The footer rect at the last render; its buttons' mouse hit-testing
    /// reads it (T59.1).
    pub(crate) footer: Cell<Rect>,
    /// The close button rect at the last render (T66.1); a click on it runs
    /// the reader's Esc key.
    pub(crate) close: Cell<Rect>,
}

impl App {
    /// Space on the focused task list (SPEC section 13): opens the reader on
    /// the selected task, done, running or pending. Does nothing on an empty
    /// list; a refused push (another modal already open) leaves every other
    /// piece of state untouched. Opening the reader keeps the status message
    /// (SPEC section 14, T20.5).
    pub(crate) fn open_reader(&mut self) -> Action {
        let Some(index) = self.selected_task_index() else {
            return Action::None;
        };
        if self.modals.push(Modal::Reader) {
            self.reader.index = index;
            self.reader.scroll.set(0);
        }
        Action::None
    }
}

/// Closes the reader (Esc, Space, the close button and the Close footer
/// button): the list cursor lands on the task last shown, the view returns
/// to the top and the task list takes the focus, since a run starting may
/// have moved the focus while the reader was open.
fn close_reader(app: &mut App) -> Action {
    app.modals.pop(Modal::Reader);
    let last = app.run.tasks.len().checked_sub(1);
    app.task_cursor = last.map(|last| app.reader.index.min(last));
    app.task_scroll = 0;
    app.task_below = 0;
    app.focus = FrameFocus::Tasks;
    Action::None
}

/// The reader's keys (SPEC section 13): Esc and Space close, Up/Down and
/// j/k scroll one line, PageUp/PageDown scroll a page, Left/Right and h/l
/// step to the previous or next task -- stopping at the list's ends and
/// starting at the top of its text -- and `e` replaces the reader with the
/// edit dialog for a pending task. Letter keys require no Ctrl; every other
/// key is swallowed, so nothing underneath reacts.
pub(crate) fn reader_key(app: &mut App, key: KeyEvent, ctrl: bool) -> Action {
    match key.code {
        KeyCode::Esc | KeyCode::Char(' ') => close_reader(app),
        KeyCode::Up | KeyCode::Char('k') if !ctrl => {
            app.reader
                .scroll
                .set(app.reader.scroll.get().saturating_sub(1));
            Action::None
        }
        KeyCode::Down | KeyCode::Char('j') if !ctrl => {
            let max = app.reader.max_scroll.get();
            app.reader
                .scroll
                .set((app.reader.scroll.get() + 1).min(max));
            Action::None
        }
        KeyCode::PageUp => {
            let page = app.reader.page.get().max(1);
            app.reader
                .scroll
                .set(app.reader.scroll.get().saturating_sub(page));
            Action::None
        }
        KeyCode::PageDown => {
            let page = app.reader.page.get().max(1);
            let max = app.reader.max_scroll.get();
            app.reader
                .scroll
                .set((app.reader.scroll.get() + page).min(max));
            Action::None
        }
        KeyCode::Left | KeyCode::Char('h') if !ctrl => {
            if app.reader.index > 0 {
                app.reader.index -= 1;
                app.reader.scroll.set(0);
            }
            Action::None
        }
        KeyCode::Right | KeyCode::Char('l') if !ctrl => {
            if app.reader.index + 1 < app.run.tasks.len() {
                app.reader.index += 1;
                app.reader.scroll.set(0);
            }
            Action::None
        }
        // `e` replaces the reader with the edit dialog, as the m menu's
        // entries replace the menu: the reader closes first -- leaving the
        // cursor on the shown task -- and the dialog opens on it. A done,
        // running or malformed task is not editable, and `e` does nothing.
        KeyCode::Char('e') if !ctrl => {
            if app.editable(app.reader.index) {
                close_reader(app);
                return app.edit_selected_task();
            }
            Action::None
        }
        _ => Action::None,
    }
}

/// The reader's mouse handling (SPEC section 13): a click on the close
/// button runs Esc, a click on a footer button runs that button's key, and a
/// wheel step scrolls one line -- up toward the top of the text, down toward
/// the end. Everything else is swallowed, so clicks underneath do nothing.
pub(crate) fn reader_mouse(app: &mut App, mouse: MouseEvent) -> Action {
    if close_clicked(&mouse, app.reader.close.get()) {
        return reader_key(app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), false);
    }
    let buttons = Modal::Reader.buttons(app);
    if let Some(code) = footer_button_code(&mouse, app.reader.footer.get(), &buttons) {
        return reader_key(app, KeyEvent::new(code, KeyModifiers::NONE), false);
    }
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            app.reader
                .scroll
                .set(app.reader.scroll.get().saturating_sub(1));
        }
        MouseEventKind::ScrollDown => {
            let max = app.reader.max_scroll.get();
            app.reader
                .scroll
                .set((app.reader.scroll.get() + 1).min(max));
        }
        _ => {}
    }
    Action::None
}

/// The index the reader should show after the task list changed from `old`
/// to `new`, where it was showing `old[at]`; `None` when that task was
/// removed, which closes the reader (SPEC section 13).
///
/// IDs are renumbered and can repeat, so neither an ID nor an index alone
/// identifies a task; the first rule that applies wins:
///
/// 1. In-place edit or no change: the lengths are equal, every other
///    position kept its `(id, description)` and the task at `at` kept its
///    ID -- only its text may have changed.
/// 2. Renumbered or moved: the description occurs the same non-zero number
///    of times in both lists; the k-th occurrence in `new`, where k is the
///    task's ordinal among `old`'s occurrences.
/// 3. Exact match: a task in `new` kept both the ID and the description.
/// 4. Edited along with other changes: the description is gone from `new`,
///    the ID is not malformed, and a task in `new` carries that ID with a
///    description that did not exist in `old` -- the last condition stops a
///    neighbour renumbered into a removed task's ID from matching.
///
/// Note that replacing a task's text under the same ID cannot be told apart
/// from an edit: rule 1 follows it either way.
pub(crate) fn follow_task(old: &[Task], new: &[Task], at: usize) -> Option<usize> {
    let tracked = old.get(at)?;
    // 1. In-place edit or no change.
    if old.len() == new.len()
        && new[at].id == tracked.id
        && old
            .iter()
            .zip(new.iter())
            .enumerate()
            .all(|(i, (o, n))| i == at || (o.id == n.id && o.description == n.description))
    {
        return Some(at);
    }
    // 2. Renumbered or moved: the same description at the same ordinal.
    let description = tracked.description.as_str();
    let old_count = old.iter().filter(|t| t.description == description).count();
    let new_count = new.iter().filter(|t| t.description == description).count();
    if old_count != 0 && old_count == new_count {
        let ordinal = old[..at]
            .iter()
            .filter(|t| t.description == description)
            .count();
        let mut seen = 0;
        for (i, task) in new.iter().enumerate() {
            if task.description == description {
                if seen == ordinal {
                    return Some(i);
                }
                seen += 1;
            }
        }
    }
    // 3. Exact match.
    if let Some(i) = new
        .iter()
        .position(|t| t.id == tracked.id && t.description == description)
    {
        return Some(i);
    }
    // 4. Edited along with other changes.
    if !tracked.is_malformed()
        && !new.iter().any(|t| t.description == description)
        && let Some(i) = new
            .iter()
            .position(|t| t.id == tracked.id && !old.iter().any(|o| o.description == t.description))
    {
        return Some(i);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use patok_core::event::{Phase, Snapshot};
    use patok_core::pipeline::PipelineState;

    fn app_with(tasks: &str) -> App {
        App::new(
            Snapshot {
                project_dir: "/home/user/demo".into(),
                phase: Phase::Startup,
                tasks: patok_core::task::parse(tasks),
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

    fn parse(text: &str) -> Vec<Task> {
        patok_core::task::parse(text)
    }

    /// One bare key press through the reader's key path.
    fn key(app: &mut App, code: KeyCode) -> Action {
        reader_key(app, KeyEvent::new(code, KeyModifiers::NONE), false)
    }

    #[test]
    fn an_unchanged_list_keeps_the_index() {
        let old = parse("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n");
        assert_eq!(follow_task(&old, &old.clone(), 0), Some(0));
        assert_eq!(follow_task(&old, &old.clone(), 1), Some(1));
        assert_eq!(follow_task(&old, &old.clone(), 2), Some(2));
    }

    #[test]
    fn an_in_place_edit_keeps_the_index() {
        let old = parse("- [ ] T1.1: a\n- [ ] T1.2: b\n");
        let new = parse("- [ ] T1.1: a\n- [ ] T1.2: b edited\n");
        assert_eq!(follow_task(&old, &new, 1), Some(1));
    }

    #[test]
    fn an_edit_to_another_tasks_text_is_followed() {
        // The tracked task takes over its neighbour's text under its own ID.
        let old = parse("- [ ] T1.1: a\n- [ ] T1.2: b\n");
        let new = parse("- [ ] T1.1: a\n- [ ] T1.2: a\n");
        assert_eq!(follow_task(&old, &new, 1), Some(1));
        // The untouched task is found by its exact (id, description) even
        // though rule 1 no longer applies to the changed neighbour.
        assert_eq!(follow_task(&old, &new, 0), Some(0));
    }

    #[test]
    fn a_removal_with_renumbering_gives_none() {
        // The tracked task is removed and its neighbour is renumbered into
        // its ID: rule 4's last condition refuses the neighbour.
        let old = parse("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n");
        let new = parse("- [ ] T1.1: a\n- [ ] T1.2: c\n");
        assert_eq!(follow_task(&old, &new, 1), None);
    }

    #[test]
    fn a_removal_above_follows_the_renumbered_task() {
        let old = parse("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n");
        let new = parse("- [ ] T1.1: b\n- [ ] T1.2: c\n");
        assert_eq!(follow_task(&old, &new, 1), Some(0));
        assert_eq!(follow_task(&old, &new, 2), Some(1));
    }

    #[test]
    fn a_move_is_followed() {
        let old = parse("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n");
        let new = parse("- [ ] T1.2: b\n- [ ] T1.1: a\n- [ ] T1.3: c\n");
        assert_eq!(follow_task(&old, &new, 0), Some(1));
        assert_eq!(follow_task(&old, &new, 1), Some(0));
        assert_eq!(follow_task(&old, &new, 2), Some(2));
    }

    #[test]
    fn a_done_flip_keeps_the_index() {
        let old = parse("- [ ] T1.1: a\n- [ ] T1.2: b\n");
        let new = parse("- [x] T1.1: a\n- [ ] T1.2: b\n");
        assert_eq!(follow_task(&old, &new, 0), Some(0));
        assert_eq!(follow_task(&old, &new, 1), Some(1));
    }

    #[test]
    fn removing_the_second_of_two_identical_tasks_gives_none() {
        let old = parse("- [ ] T1.1: same\n- [ ] T1.2: same\n");
        let new = parse("- [ ] T1.1: same\n");
        assert_eq!(follow_task(&old, &new, 1), None);
        // The first of the two is still found by its exact match.
        assert_eq!(follow_task(&old, &new, 0), Some(0));
    }

    #[test]
    fn an_edit_along_with_other_changes_is_followed_by_id() {
        // Every task's text changed, so only the ID identifies the task.
        let old = parse("- [ ] T1.1: a\n- [ ] T1.2: b\n");
        let new = parse("- [ ] T1.1: a2\n- [ ] T1.2: b2\n");
        assert_eq!(follow_task(&old, &new, 1), Some(1));
    }

    #[test]
    fn space_opens_the_reader_on_the_selected_task() {
        let mut app = app_with("- [x] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n");
        app.task_cursor = Some(1);
        assert_eq!(app.open_reader(), Action::None);
        assert_eq!(app.modals.top(), Some(Modal::Reader));
        assert_eq!(app.reader.index, 1);
        assert_eq!(app.reader.scroll.get(), 0);
        // Empty list: nothing opens.
        let mut empty = app_with("");
        assert_eq!(empty.open_reader(), Action::None);
        assert_eq!(empty.modals.top(), None);
        // A refused push (another modal open) leaves the state untouched.
        let mut busy = app_with("- [ ] T1.1: a\n");
        busy.open_menu();
        assert_eq!(busy.open_reader(), Action::None);
        assert_eq!(busy.modals.top(), Some(Modal::Menu));
    }

    #[test]
    fn esc_and_space_close_leaving_the_cursor_on_the_shown_task() {
        for code in [KeyCode::Esc, KeyCode::Char(' ')] {
            let mut app = app_with("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n");
            app.focus = FrameFocus::Output;
            app.task_cursor = Some(0);
            app.open_reader();
            app.reader.index = 2;
            assert_eq!(
                reader_key(&mut app, KeyEvent::new(code, KeyModifiers::NONE), false),
                Action::None
            );
            assert_eq!(app.modals.top(), None, "{code:?}");
            assert_eq!(app.task_cursor, Some(2), "{code:?}");
            assert_eq!(app.task_scroll, 0, "{code:?}");
            assert_eq!(app.focus, FrameFocus::Tasks, "{code:?}");
        }
    }

    #[test]
    fn scrolling_clamps_at_both_ends() {
        let mut app = app_with("- [ ] T1.1: a\n");
        app.open_reader();
        app.reader.max_scroll.set(5);
        app.reader.page.set(3);
        assert_eq!(key(&mut app, KeyCode::Up), Action::None);
        assert_eq!(app.reader.scroll.get(), 0, "clamped at the top");
        assert_eq!(key(&mut app, KeyCode::Char('k')), Action::None);
        assert_eq!(app.reader.scroll.get(), 0);
        for _ in 0..10 {
            key(&mut app, KeyCode::Down);
        }
        assert_eq!(app.reader.scroll.get(), 5, "clamped at the bottom");
        key(&mut app, KeyCode::PageUp);
        assert_eq!(app.reader.scroll.get(), 2, "a page is the page size");
        key(&mut app, KeyCode::PageUp);
        assert_eq!(app.reader.scroll.get(), 0);
        key(&mut app, KeyCode::PageDown);
        assert_eq!(app.reader.scroll.get(), 3);
        for _ in 0..10 {
            key(&mut app, KeyCode::PageDown);
        }
        assert_eq!(app.reader.scroll.get(), 5, "page scrolling clamps too");
        // Ctrl+letter is swallowed, not scrolled.
        assert_eq!(
            reader_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
                true
            ),
            Action::None
        );
        assert_eq!(app.reader.scroll.get(), 5);
    }

    #[test]
    fn left_and_right_step_the_task_and_reset_the_scroll() {
        let mut app = app_with("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n");
        app.open_reader();
        app.reader.index = 1;
        app.reader.scroll.set(4);
        key(&mut app, KeyCode::Left);
        assert_eq!(app.reader.index, 0);
        assert_eq!(app.reader.scroll.get(), 0, "the scroll resets on a step");
        key(&mut app, KeyCode::Left);
        assert_eq!(app.reader.index, 0, "stops at the first task");
        key(&mut app, KeyCode::Char('h'));
        assert_eq!(app.reader.index, 0);
        key(&mut app, KeyCode::Right);
        assert_eq!(app.reader.index, 1);
        key(&mut app, KeyCode::Char('l'));
        assert_eq!(app.reader.index, 2);
        key(&mut app, KeyCode::Right);
        assert_eq!(app.reader.index, 2, "stops at the last task");
        assert_eq!(app.reader.scroll.get(), 0);
    }

    #[test]
    fn e_replaces_the_reader_with_the_edit_dialog_for_a_pending_task() {
        let mut app = app_with("- [x] T1.1: a\n- [ ] T1.2: b\n");
        app.task_cursor = Some(1);
        app.open_reader();
        assert_eq!(
            reader_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
                false
            ),
            Action::None
        );
        assert_eq!(app.modals.top(), Some(Modal::Dialog));
        assert_eq!(app.dialog.kind, crate::app::DialogKind::Edit);
        assert_eq!(app.dialog.edit_id, "T1.2");
        assert_eq!(app.dialog.editor.text(), "b");
        assert_eq!(
            app.task_cursor,
            Some(1),
            "the cursor follows the shown task"
        );
    }

    #[test]
    fn e_does_nothing_for_a_done_or_running_task() {
        let mut app = app_with("- [x] T1.1: a\n- [ ] T1.2: b\n");
        app.task_cursor = Some(0);
        app.open_reader();
        assert_eq!(
            reader_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
                false
            ),
            Action::None
        );
        assert_eq!(app.modals.top(), Some(Modal::Reader), "the reader stays");
        app.reader.index = 1;
        app.run.current_task = Some("T1.2".into());
        assert_eq!(
            reader_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
                false
            ),
            Action::None
        );
        assert_eq!(app.modals.top(), Some(Modal::Reader));
    }

    #[test]
    fn every_other_key_is_swallowed() {
        let mut app = app_with("- [ ] T1.1: a\n- [ ] T1.2: b\n");
        app.task_cursor = Some(1);
        app.open_reader();
        for code in [
            KeyCode::Char('a'),
            KeyCode::Char('d'),
            KeyCode::Char('q'),
            KeyCode::Tab,
            KeyCode::Enter,
            KeyCode::Char('m'),
        ] {
            assert_eq!(
                reader_key(&mut app, KeyEvent::new(code, KeyModifiers::NONE), false),
                Action::None,
                "{code:?}"
            );
            assert_eq!(app.modals.top(), Some(Modal::Reader), "{code:?}");
        }
        assert!(!app.run.stopping);
        assert_eq!(app.focus, FrameFocus::Tasks);
    }
}
