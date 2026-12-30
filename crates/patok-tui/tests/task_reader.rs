//! The task reader popup (SPEC section 13, T18.1): Space on the focused task
//! list opens a fixed-size modal on the selected task -- title with ID, state
//! and position, word-wrapped full text, scrolling by line, page and wheel
//! with a scrollbar and a line-range readout, previous and next task with
//! left/right or h/l, `e` to edit a pending task, Esc or Space to close with
//! the list cursor on the task last shown, clickable footer buttons -- staying
//! on the same task while the list changes and closing if it is removed.
//! T18.2: a left click on a task row selects it (focusing the list first if
//! needed) and a click on the already selected row opens the reader.

mod support;

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use patok_core::event::EngineEvent;
use patok_core::task;
use patok_tui::{
    Action, App, DialogKind, FrameFocus, Modal, close_button_rect, dialog_area, footer_button_rects,
};
use ratatui::layout::{Margin, Rect};

use support::{draw, draw_buffer, mouse, press};

/// The demo task list: one done, two pending.
const TASKS: &str = "- [x] T1.1: done task\n- [ ] T1.2: second task\n- [ ] T1.3: third task\n";

/// A task list whose first task's description wraps to 25 lines at the
/// reader's 68-column wrap width on an 80x24 screen: 150 ten-column words,
/// six to a line (6*10 + 5 spaces = 65 columns; seven would be 76).
fn long_tasks() -> String {
    let words = vec!["abcdefghij"; 150].join(" ");
    format!("- [ ] T1.1: {words}\n- [ ] T1.2: short\n")
}

fn reader_app(tasks: &str) -> App {
    support::app(tasks, "", BTreeMap::new(), None)
}

/// The reader's modal area on an 80x24 screen: the shared dialog area.
fn area() -> Rect {
    dialog_area(Rect::new(0, 0, 80, 24))
}

/// The reader's footer row on an 80x24 screen: the last inner row.
fn footer() -> Rect {
    let inner = area().inner(Margin::new(1, 1));
    Rect::new(inner.x, inner.bottom() - 1, inner.width, 1)
}

/// The line-range readout rendered on the reader's bottom border, as
/// (first, last, total); `None` when no readout shows.
fn readout(screen: &str) -> Option<(usize, usize, usize)> {
    for line in screen.lines() {
        for token in line.split([' ', '·']) {
            let Some((range, total)) = token.split_once('/') else {
                continue;
            };
            let Some((first, last)) = range.split_once('-') else {
                continue;
            };
            if let (Ok(first), Ok(last), Ok(total)) = (first.parse(), last.parse(), total.parse()) {
                return Some((first, last, total));
            }
        }
    }
    None
}

/// Opens the reader with Space on the focused task list and asserts it opened.
fn open(app: &mut App) {
    assert_eq!(app.focus, FrameFocus::Tasks);
    assert_eq!(press(app, KeyCode::Char(' ')), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Reader]);
}

/// A left click at the centre of `rect`.
fn click(app: &mut App, rect: Rect) -> Action {
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rect.x + rect.width / 2,
        rect.y + rect.height / 2,
    ))
}

/// A left click on the task list's content row `row` (0-based within the
/// content rect the last render recorded), at the row's second column.
fn click_task_row(app: &mut App, row: u16) -> Action {
    let rows = app.layout.task_rows.get();
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows.x + 1,
        rows.y + row,
    ))
}

/// A task list long enough to scroll on an 80x24 screen: 20 done tasks, then
/// 20 pending, so the auto view anchors a third of the way above the first
/// pending task and the wheel can scroll the view up from it.
fn scroll_tasks() -> String {
    let mut text = String::new();
    for n in 1..=20 {
        text.push_str(&format!("- [x] T2.{n}: done thing {n}\n"));
    }
    for n in 21..=40 {
        text.push_str(&format!("- [ ] T2.{n}: later thing {n}\n"));
    }
    text
}

#[test]
fn space_opens_the_reader_on_done_running_and_pending_tasks() {
    // Pending: the selection follows the first pending task.
    let mut app = reader_app(TASKS);
    open(&mut app);
    let screen = draw(&app, 80, 24);
    assert!(screen.contains(" T1.2 · pending · 2/3 "), "{screen}");
    // Done: the selection falls back to the last row when all are done.
    let mut app = reader_app("- [x] T1.1: done task\n");
    open(&mut app);
    let screen = draw(&app, 80, 24);
    assert!(screen.contains(" T1.1 · done · 1/1 "), "{screen}");
    // Running: the engine's current task.
    let mut app = reader_app("- [ ] T1.1: running task\n");
    app.run.current_task = Some("T1.1".into());
    open(&mut app);
    let screen = draw(&app, 80, 24);
    assert!(screen.contains(" T1.1 · running · 1/1 "), "{screen}");
}

#[test]
fn space_does_nothing_with_the_output_focused_or_an_empty_list() {
    let mut app = reader_app(TASKS);
    app.focus = FrameFocus::Output;
    assert_eq!(press(&mut app, KeyCode::Char(' ')), Action::None);
    assert!(app.open_modals().is_empty());
    let mut empty = reader_app("");
    assert_eq!(press(&mut empty, KeyCode::Char(' ')), Action::None);
    assert!(empty.open_modals().is_empty());
    // Enter keeps its own meaning: it starts the build loop.
    let mut app = reader_app(TASKS);
    assert_eq!(press(&mut app, KeyCode::Enter), Action::StartBuild);
    assert!(app.open_modals().is_empty());
}

#[test]
fn the_frame_size_is_fixed_and_the_title_tracks_the_task() {
    // Short and long tasks render the same fixed-size modal.
    for tasks in [TASKS.to_string(), long_tasks()] {
        let mut app = reader_app(&tasks);
        open(&mut app);
        let buffer = draw_buffer(&app);
        let area = area();
        assert_eq!(buffer[(area.x, area.y)].symbol(), "┌");
        assert_eq!(buffer[(area.right() - 1, area.y)].symbol(), "┐");
        assert_eq!(buffer[(area.x, area.bottom() - 1)].symbol(), "└");
        assert_eq!(buffer[(area.right() - 1, area.bottom() - 1)].symbol(), "┘");
    }
    // Left/Right and h/l step the position in the title and stop at the ends.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(0);
    open(&mut app);
    assert!(draw(&app, 80, 24).contains(" T1.1 · done · 1/3 "));
    press(&mut app, KeyCode::Right);
    assert!(draw(&app, 80, 24).contains(" T1.2 · pending · 2/3 "));
    press(&mut app, KeyCode::Char('l'));
    assert!(draw(&app, 80, 24).contains(" T1.3 · pending · 3/3 "));
    press(&mut app, KeyCode::Right);
    assert!(
        draw(&app, 80, 24).contains(" T1.3 · pending · 3/3 "),
        "stops at the last task"
    );
    press(&mut app, KeyCode::Left);
    assert!(draw(&app, 80, 24).contains(" T1.2 · pending · 2/3 "));
    press(&mut app, KeyCode::Char('h'));
    assert!(draw(&app, 80, 24).contains(" T1.1 · done · 1/3 "));
    press(&mut app, KeyCode::Left);
    assert!(
        draw(&app, 80, 24).contains(" T1.1 · done · 1/3 "),
        "stops at the first task"
    );
}

#[test]
fn the_readout_and_scrollbar_appear_only_on_overflow() {
    // The scrollbar column is the body's last column: the modal area's right
    // edge less the border and the gap column; the body's first row is the
    // area's top row plus the border.
    let scrollbar_column = area().right() - 2;
    let body_top = area().y + 1;
    // A short task: no readout, no scrollbar.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(1);
    open(&mut app);
    let screen = draw(&app, 80, 24);
    assert_eq!(readout(&screen), None, "{screen}");
    let buffer = draw_buffer(&app);
    assert_eq!(buffer[(scrollbar_column, body_top)].symbol(), " ");
    // A long task: the readout sits on the modal's bottom border and the
    // scrollbar draws its thumb at the top of the body's right column.
    let mut app = reader_app(&long_tasks());
    open(&mut app);
    let screen = draw(&app, 80, 24);
    assert_eq!(readout(&screen), Some((1, 17, 25)), "{screen}");
    // The readout ends against the bottom-right corner, so the footer
    // buttons can never clip it; the scroll hint fits the footer at this
    // width now that the readout no longer shares the row.
    let bottom = screen
        .lines()
        .nth(usize::from(area().bottom() - 1))
        .unwrap();
    assert!(bottom.contains(" 1-17/25 ┘"), "{screen}");
    assert!(screen.contains("↑↓ scroll"), "{screen}");
    let buffer = draw_buffer(&app);
    assert_eq!(buffer[(scrollbar_column, body_top)].symbol(), "┃");
    assert_eq!(buffer[(scrollbar_column, body_top + 16)].symbol(), "│");
}

#[test]
fn the_readout_stays_whole_on_a_narrow_terminal() {
    // A 60-column terminal: the modal is the shared dialog area, 60x20, so
    // the body is 17 rows and the wrap width is 56 -- five ten-column words
    // to a line, so `long_tasks()` wraps to 30 lines.
    let area = dialog_area(Rect::new(0, 0, 60, 24));
    assert_eq!(area, Rect::new(0, 2, 60, 20));
    let bottom = usize::from(area.bottom() - 1);
    // A pending task, so all four buttons crowd the footer row.
    let mut app = reader_app(&long_tasks());
    open(&mut app);
    let screen = draw(&app, 60, 24);
    assert_eq!(readout(&screen), Some((1, 17, 30)), "{screen}");
    // The whole readout shows on the bottom border at this width, and the
    // buttons still render.
    let row = screen.lines().nth(bottom).unwrap();
    assert!(row.contains(" 1-17/30 ┘"), "{screen}");
    assert!(screen.contains("[ e ] Edit"), "{screen}");
    assert!(screen.contains("[ Esc ] Close"), "{screen}");
    // Longer counts stay whole too: 600 of the same words wrap to 120 lines.
    let words = vec!["abcdefghij"; 600].join(" ");
    let mut app = reader_app(&format!("- [ ] T1.1: {words}\n- [ ] T1.2: short\n"));
    open(&mut app);
    // The first render sets the scroll limits the keys clamp against.
    let screen = draw(&app, 60, 24);
    let row = screen.lines().nth(bottom).unwrap();
    assert!(row.contains(" 1-17/120 ┘"), "{screen}");
    for _ in 0..10 {
        press(&mut app, KeyCode::PageDown);
    }
    let screen = draw(&app, 60, 24);
    let row = screen.lines().nth(bottom).unwrap();
    assert!(row.contains(" 104-120/120 ┘"), "{screen}");
}

#[test]
fn scrolling_by_line_page_and_wheel_clamps_at_both_ends() {
    let mut app = reader_app(&long_tasks());
    open(&mut app);
    // The first render sets the scroll limits the keys clamp against.
    assert_eq!(readout(&draw(&app, 80, 24)), Some((1, 17, 25)));
    press(&mut app, KeyCode::Down);
    assert_eq!(readout(&draw(&app, 80, 24)), Some((2, 18, 25)));
    press(&mut app, KeyCode::Char('j'));
    assert_eq!(readout(&draw(&app, 80, 24)), Some((3, 19, 25)));
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('k'));
    assert_eq!(readout(&draw(&app, 80, 24)), Some((1, 17, 25)));
    press(&mut app, KeyCode::Up);
    assert_eq!(
        readout(&draw(&app, 80, 24)),
        Some((1, 17, 25)),
        "clamped at the top"
    );
    // A page is the body's height; the scroll clamps at the last full page.
    press(&mut app, KeyCode::PageDown);
    assert_eq!(readout(&draw(&app, 80, 24)), Some((9, 25, 25)));
    press(&mut app, KeyCode::PageDown);
    assert_eq!(
        readout(&draw(&app, 80, 24)),
        Some((9, 25, 25)),
        "clamped at the bottom"
    );
    press(&mut app, KeyCode::PageUp);
    assert_eq!(readout(&draw(&app, 80, 24)), Some((1, 17, 25)));
    // The wheel scrolls one line per step, toward the top on ScrollUp.
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::ScrollDown, 40, 10)),
        Action::None
    );
    assert_eq!(readout(&draw(&app, 80, 24)), Some((2, 18, 25)));
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::ScrollUp, 40, 10)),
        Action::None
    );
    assert_eq!(readout(&draw(&app, 80, 24)), Some((1, 17, 25)));
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::ScrollUp, 40, 10)),
        Action::None
    );
    assert_eq!(
        readout(&draw(&app, 80, 24)),
        Some((1, 17, 25)),
        "the wheel clamps at the top too"
    );
    for _ in 0..20 {
        app.on_mouse(mouse(MouseEventKind::ScrollDown, 40, 10));
    }
    assert_eq!(
        readout(&draw(&app, 80, 24)),
        Some((9, 25, 25)),
        "the wheel clamps at the bottom too"
    );
}

#[test]
fn stepping_the_task_resets_the_scroll_only_when_the_task_changes() {
    let mut app = reader_app(&long_tasks());
    open(&mut app);
    draw(&app, 80, 24);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(readout(&draw(&app, 80, 24)), Some((4, 20, 25)));
    // At the first task, Left changes nothing -- and the scroll stays.
    press(&mut app, KeyCode::Left);
    assert_eq!(
        readout(&draw(&app, 80, 24)),
        Some((4, 20, 25)),
        "an unchanged index keeps the scroll"
    );
    // Stepping to the next task starts at the top of its text.
    press(&mut app, KeyCode::Right);
    let screen = draw(&app, 80, 24);
    assert!(screen.contains(" T1.2 · pending · 2/2 "), "{screen}");
    assert_eq!(readout(&screen), None, "the short task does not overflow");
}

#[test]
fn e_opens_the_edit_dialog_for_a_pending_task_only() {
    // Pending: `e` replaces the reader with the edit dialog, prefilled.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(1);
    open(&mut app);
    assert!(draw(&app, 80, 24).contains("[ e ] Edit"));
    assert_eq!(press(&mut app, KeyCode::Char('e')), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Dialog]);
    assert_eq!(app.dialog.kind, DialogKind::Edit);
    assert_eq!(app.dialog.edit_id, "T1.2");
    assert_eq!(app.dialog.editor.text(), "second task");
    // Done: `e` does nothing and the button is not advertised.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(0);
    open(&mut app);
    let screen = draw(&app, 80, 24);
    assert!(!screen.contains("[ e ]"), "{screen}");
    assert_eq!(press(&mut app, KeyCode::Char('e')), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Reader]);
    // Running: the same.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(1);
    app.run.current_task = Some("T1.2".into());
    open(&mut app);
    let screen = draw(&app, 80, 24);
    assert!(!screen.contains("[ e ]"), "{screen}");
    assert_eq!(press(&mut app, KeyCode::Char('e')), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Reader]);
}

#[test]
fn esc_space_and_the_close_button_leave_the_cursor_on_the_last_shown_task() {
    for code in [KeyCode::Esc, KeyCode::Char(' ')] {
        let mut app = reader_app(TASKS);
        app.task_cursor = Some(0);
        open(&mut app);
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Right);
        assert_eq!(press(&mut app, code), Action::None);
        assert!(app.open_modals().is_empty(), "{code:?}");
        assert_eq!(app.task_cursor, Some(2), "{code:?}");
        assert_eq!(app.task_scroll, 0, "{code:?}");
        assert_eq!(app.focus, FrameFocus::Tasks, "{code:?}");
    }
    // The title row's [x] button runs the same close.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(0);
    open(&mut app);
    press(&mut app, KeyCode::Right);
    draw(&app, 80, 24);
    assert_eq!(click(&mut app, close_button_rect(area())), Action::None);
    assert!(app.open_modals().is_empty());
    assert_eq!(app.task_cursor, Some(1));
}

#[test]
fn each_footer_button_click_works() {
    // A pending task shows all four buttons; the rects are computed from the
    // same list the renderer draws.
    let buttons = [
        ("←", "Prev"),
        ("→", "Next"),
        ("e", "Edit"),
        ("Esc", "Close"),
    ];
    let rects = footer_button_rects(footer(), &buttons);
    // Next, then Prev: the shown task steps.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(1);
    open(&mut app);
    draw(&app, 80, 24);
    assert_eq!(click(&mut app, rects[1]), Action::None);
    assert!(draw(&app, 80, 24).contains(" T1.3 · pending · 3/3 "));
    assert_eq!(click(&mut app, rects[0]), Action::None);
    assert!(draw(&app, 80, 24).contains(" T1.2 · pending · 2/3 "));
    // Edit: the edit dialog replaces the reader.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(1);
    open(&mut app);
    draw(&app, 80, 24);
    assert_eq!(click(&mut app, rects[2]), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Dialog]);
    assert_eq!(app.dialog.edit_id, "T1.2");
    // Close: the reader closes with the cursor on the shown task.
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(1);
    open(&mut app);
    press(&mut app, KeyCode::Right);
    draw(&app, 80, 24);
    assert_eq!(click(&mut app, rects[3]), Action::None);
    assert!(app.open_modals().is_empty());
    assert_eq!(app.task_cursor, Some(2));
}

#[test]
fn keys_and_clicks_underneath_do_nothing() {
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(1);
    open(&mut app);
    draw(&app, 80, 24);
    for code in [
        KeyCode::Char('a'),
        KeyCode::Char('d'),
        KeyCode::Char('q'),
        KeyCode::Char('m'),
        KeyCode::Char('t'),
        KeyCode::Char('?'),
        KeyCode::Tab,
        KeyCode::Enter,
    ] {
        assert_eq!(press(&mut app, code), Action::None, "{code:?}");
        assert_eq!(app.open_modals(), vec![Modal::Reader], "{code:?}");
    }
    assert!(!app.run.stopping);
    assert!(!app.dialog_open());
    assert_eq!(app.focus, FrameFocus::Tasks);
    // Clicks underneath -- the output frame, the status bar, the modal's own
    // body away from its buttons -- change nothing.
    for (column, row) in [(1, 1), (40, 23), (40, 10)] {
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row)),
            Action::None
        );
        assert_eq!(app.open_modals(), vec![Modal::Reader]);
    }
    assert_eq!(app.focus, FrameFocus::Tasks);
    assert_eq!(app.task_cursor, Some(1));
}

#[test]
fn the_reader_stays_on_its_task_while_the_list_changes() {
    let mut app = reader_app(TASKS);
    app.task_cursor = Some(1);
    open(&mut app);
    draw(&app, 80, 24);
    // An unchanged list keeps the reader on its task.
    app.apply(EngineEvent::TasksChanged {
        tasks: task::parse(TASKS),
    });
    assert_eq!(app.open_modals(), vec![Modal::Reader]);
    assert!(draw(&app, 80, 24).contains(" T1.2 · pending · 2/3 "));
    // An in-place edit keeps the reader on the task and shows the new text.
    app.apply(EngineEvent::TasksChanged {
        tasks: task::parse(&TASKS.replace("second task", "second task edited")),
    });
    assert_eq!(app.open_modals(), vec![Modal::Reader]);
    let screen = draw(&app, 80, 24);
    assert!(screen.contains(" T1.2 · pending · 2/3 "), "{screen}");
    assert!(screen.contains("second task edited"), "{screen}");
    // A removal above follows the renumbered task.
    app.apply(EngineEvent::TasksChanged {
        tasks: task::parse("- [ ] T1.1: second task edited\n- [ ] T1.2: third task\n"),
    });
    assert_eq!(app.open_modals(), vec![Modal::Reader]);
    assert!(draw(&app, 80, 24).contains(" T1.1 · pending · 1/2 "));
    // Removing the shown task closes the reader.
    app.apply(EngineEvent::TasksChanged {
        tasks: task::parse("- [ ] T1.1: third task\n"),
    });
    assert!(app.open_modals().is_empty());
}

#[test]
fn a_click_selects_a_row_and_a_click_on_the_selected_row_opens_the_reader() {
    let mut app = reader_app(TASKS);
    // Start with the output frame focused, so the task list is unfocused.
    app.focus = FrameFocus::Output;
    draw(&app, 80, 24);
    // The default selection is the first pending task (index 1), shown on
    // content row 1 - offset.
    assert_eq!(app.selected_task_index(), Some(1));
    let offset = app.layout.task_offset.get();
    // A first click on the default row of the unfocused list focuses the
    // list and selects the row, without opening the reader.
    assert_eq!(click_task_row(&mut app, (1 - offset) as u16), Action::None);
    assert_eq!(app.focus, FrameFocus::Tasks);
    assert_eq!(app.task_cursor, Some(1));
    assert_eq!(app.selected_task_index(), Some(1));
    assert!(app.open_modals().is_empty(), "no reader on the first click");
    // A click on another row selects it, still without opening the reader.
    // The focused list resizes the frames, so re-read the recorded geometry.
    draw(&app, 80, 24);
    let offset = app.layout.task_offset.get();
    assert_eq!(click_task_row(&mut app, (2 - offset) as u16), Action::None);
    assert_eq!(app.selected_task_index(), Some(2));
    assert!(app.open_modals().is_empty());
    // A click on the already selected row opens the reader on that task.
    draw(&app, 80, 24);
    let offset = app.layout.task_offset.get();
    assert_eq!(click_task_row(&mut app, (2 - offset) as u16), Action::None);
    assert_eq!(app.open_modals(), vec![Modal::Reader]);
    let screen = draw(&app, 80, 24);
    assert!(screen.contains(" T1.3 · pending · 3/3 "), "{screen}");
}

#[test]
fn clicks_off_the_task_rows_select_nothing() {
    let mut app = reader_app(TASKS);
    draw(&app, 80, 24);
    let rows = app.layout.task_rows.get();
    let tasks = app.layout.tasks_area.get();
    let before = (app.task_cursor, app.selected_task_index());
    // The frame's top border row, above the content rect.
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows.x + 1,
        tasks.y,
    ));
    // A blank content row below the last of the three tasks.
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows.x + 1,
        rows.y + 5,
    ));
    // The hints strip row the focused frame reserves below the content.
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows.x + 1,
        rows.y + rows.height,
    ));
    assert_eq!((app.task_cursor, app.selected_task_index()), before);
    assert!(app.open_modals().is_empty());
    // A collapsed frame records no rows: on a short terminal with the output
    // focused the task list is a single line, and a click on it selects
    // nothing (it only focuses the frame).
    let mut short = reader_app(TASKS);
    short.focus = FrameFocus::Output;
    draw(&short, 80, 20);
    assert_eq!(short.layout.tasks_area.get().height, 1);
    let line = short.layout.tasks_area.get();
    short.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        line.x + 2,
        line.y,
    ));
    assert_eq!(short.task_cursor, None);
    assert_eq!(short.selected_task_index(), Some(1));
    assert!(short.open_modals().is_empty());
}

#[test]
fn a_click_on_a_wheel_scrolled_list_selects_the_row_under_the_pointer() {
    let mut app = reader_app(&scroll_tasks());
    draw(&app, 80, 24);
    let rows = app.layout.task_rows.get();
    // Wheel-scroll the view up from the auto view, toward earlier tasks.
    for _ in 0..3 {
        app.on_mouse(mouse(MouseEventKind::ScrollUp, rows.x + 1, rows.y + 1));
    }
    draw(&app, 80, 24);
    let offset = app.layout.task_offset.get();
    assert!(
        offset < app.layout.task_follow.get(),
        "the wheel scrolled the view up from the follow anchor"
    );
    // A click on the top visible row -- above the follow anchor -- selects
    // the task under the pointer without opening the reader (the selection
    // was the first pending task).
    assert_eq!(click_task_row(&mut app, 0), Action::None);
    assert_eq!(app.selected_task_index(), Some(offset));
    assert!(app.open_modals().is_empty());
    // The next render keeps the same first visible row: the selection moves
    // the follow anchor down to the clicked row and the scroll compensates.
    draw(&app, 80, 24);
    assert_eq!(app.layout.task_offset.get(), offset);
    // Wheel-scroll up again and click a row below the follow anchor: the
    // wheel scroll survives the selection.
    for _ in 0..2 {
        app.on_mouse(mouse(MouseEventKind::ScrollUp, rows.x + 1, rows.y + 1));
    }
    draw(&app, 80, 24);
    let offset = app.layout.task_offset.get();
    assert_eq!(click_task_row(&mut app, 5), Action::None);
    assert_eq!(app.selected_task_index(), Some(offset + 5));
    assert!(app.open_modals().is_empty());
    draw(&app, 80, 24);
    assert_eq!(app.layout.task_offset.get(), offset);
}
