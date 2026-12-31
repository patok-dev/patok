//! Screen snapshots rendered with ratatui's `TestBackend`.

mod support;

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use patok_core::event::{
    AgentEvent, AgentSlot, EngineEvent, Phase, SessionOutcome, Snapshot, TaskOutcome, Usage,
};
use patok_core::pipeline::PipelineState;
use patok_core::task;
use patok_tui::{
    Action, App, FrameFocus, format_elapsed, output_title, output_title_parts, output_title_spans,
    render,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use support::{ctrl, draw, draw_buffer, draw_buffer_of, mouse, press, snapshot};

const TASKS: &str = "## Group 1\n- [x] T1.1: scaffold the workspace\n- [ ] T1.2: add the parser for task files\n- [ ] T1.3: wire the engine to the shell\n";

fn app() -> App {
    support::app(TASKS, "", BTreeMap::new(), None)
}

fn agent(event: AgentEvent) -> EngineEvent {
    EngineEvent::Agent { event, slot: None }
}

#[test]
fn idle_dashboard() {
    let app = app();
    insta::assert_snapshot!(draw(&app, 80, 14));
}

/// The idle strip's other face (T46.1): a complete queue points Enter at a
/// discovery round instead of the build loop.
#[test]
fn idle_dashboard_with_a_complete_queue() {
    let mut app = app();
    app.apply(EngineEvent::TasksChanged {
        tasks: task::parse(&TASKS.replace("[ ]", "[x]")),
    });
    assert!(app.run.tasks.iter().all(|t| t.done));
    insta::assert_snapshot!(draw(&app, 80, 14));
}

/// The tasks frame title reads ` Tasks | done/total - N left ` with only the
/// word `Tasks` in the frame's title colour and everything after it -- the
/// pipe separator, the three counts, the slash, the dash and the word `left`
/// -- in the theme's low-emphasis detail colour (T67.1); the counts track the
/// live task state and the split holds in every theme.
#[test]
fn tasks_frame_title_counts_and_colours() {
    use patok_config::Theme as ThemeKey;
    use patok_tui::Theme;
    use ratatui::buffer::Buffer;
    use ratatui::style::Color;

    /// Asserts the cells from (x, y) spell `text` in `expected`.
    fn assert_segment(buffer: &Buffer, x: u16, y: u16, text: &str, expected: Color) {
        for (i, ch) in text.chars().enumerate() {
            let cell = &buffer[(x + i as u16, y)];
            assert_eq!(
                cell.symbol(),
                ch.to_string(),
                "cell ({}, {})",
                x + i as u16,
                y
            );
            assert_eq!(
                cell.style().fg,
                Some(expected),
                "cell ({}, {})",
                x + i as u16,
                y
            );
        }
    }

    /// Draws `app` and checks its tasks frame title reads
    /// ` Tasks | done/total - N left ` with the word `Tasks` in the frame's
    /// title colour (`theme.foreground`, what the base-style paint leaves
    /// unstyled title cells with) and every other part in `detail`.
    fn assert_title(app: &App, done: usize, total: usize, left: usize, theme: Theme) {
        let buffer = draw_buffer(app);
        let tasks = app.layout.tasks_area.get();
        let (x, y) = (tasks.x + 1, tasks.y);
        let (title, detail) = (theme.foreground, theme.muted_text);
        assert_segment(&buffer, x, y, " Tasks", title);
        let mut x = x + " Tasks".len() as u16;
        assert_segment(&buffer, x, y, " | ", detail);
        x += " | ".len() as u16;
        assert_segment(&buffer, x, y, &done.to_string(), detail);
        x += done.to_string().len() as u16;
        assert_segment(&buffer, x, y, "/", detail);
        x += 1;
        assert_segment(&buffer, x, y, &total.to_string(), detail);
        x += total.to_string().len() as u16;
        assert_segment(&buffer, x, y, " - ", detail);
        x += " - ".len() as u16;
        assert_segment(&buffer, x, y, &left.to_string(), detail);
        x += left.to_string().len() as u16;
        assert_segment(&buffer, x, y, " left ", detail);
    }

    // Mixed queue: one of three done, so two are left; only the word `Tasks`
    // keeps the title colour and everything after it is gray in the default
    // theme.
    assert_title(&app(), 1, 3, 2, Theme::DARK);
    assert!(draw(&app(), 80, 24).contains(" Tasks | 1/3 - 2 left "));

    // Completing every task drops the left count to zero on the next frame...
    let mut complete = app();
    complete.apply(EngineEvent::TasksChanged {
        tasks: task::parse(&TASKS.replace("[ ]", "[x]")),
    });
    assert_title(&complete, 3, 3, 0, Theme::DARK);

    // ...and uncompleting one brings it back through the same render path.
    let mut uncompleted = complete;
    uncompleted.apply(EngineEvent::TasksChanged {
        tasks: task::parse(TASKS),
    });
    assert_title(&uncompleted, 1, 3, 2, Theme::DARK);

    // An empty queue reads zero, zero and zero and keeps its placeholder.
    let mut empty = app();
    empty.apply(EngineEvent::TasksChanged { tasks: vec![] });
    assert_title(&empty, 0, 0, 0, Theme::DARK);
    assert!(draw(&empty, 80, 24).contains("no tasks in TASKS.md"));

    // The split holds under palette themes too: the muted role recolours with
    // the active theme instead of a fixed literal, in both a dark and a light
    // palette.
    let mut themed = app();
    themed.tui.theme = ThemeKey::TokyoNightDark;
    themed.tui.truecolor = Some(true);
    let palette = Theme::resolve(ThemeKey::TokyoNightDark, Some(true));
    assert_ne!(palette.muted_text, Theme::DARK.muted_text);
    assert_ne!(palette.foreground, Theme::DARK.foreground);
    assert_title(&themed, 1, 3, 2, palette);

    let mut light = app();
    light.tui.theme = ThemeKey::CatppuccinLatte;
    light.tui.truecolor = Some(true);
    let resolved = Theme::resolve(ThemeKey::CatppuccinLatte, Some(true));
    assert_ne!(resolved.muted_text, palette.muted_text);
    assert_ne!(resolved.foreground, palette.foreground);
    assert_title(&light, 1, 3, 2, resolved);
}

/// Renders `app` at 80x24 and returns the buffer with the task list's
/// content rect, for cell-level row assertions.
fn rendered_tasks(app: &App) -> (ratatui::buffer::Buffer, ratatui::layout::Rect) {
    let buffer = draw_buffer(app);
    (buffer, app.layout.task_rows.get())
}

/// The symbols of the content row `row`, one per column. Cell-level, because
/// `draw` concatenates one symbol per cell and the cell following a wide
/// character carries a padding space, so it cannot measure columns.
fn row_cells(
    buffer: &ratatui::buffer::Buffer,
    content: ratatui::layout::Rect,
    row: u16,
) -> Vec<String> {
    (0..content.width)
        .map(|i| {
            buffer[(content.x + i, content.y + row)]
                .symbol()
                .to_string()
        })
        .collect()
}

/// A task row whose text does not fit the frame ends in `…` (SPEC section
/// 13, T18.3), measured in display columns so wide characters count double;
/// a row that fits keeps its full text.
#[test]
fn long_task_rows_end_with_an_ellipsis() {
    // A long ASCII description overflows the content rect, so the row fills
    // every column and ends in the ellipsis on the last one.
    let tasks = format!("- [ ] T1.1: {}\n- [ ] T1.2: short\n", "word ".repeat(40));
    let app = support::app(&tasks, "", BTreeMap::new(), None);
    let (buffer, content) = rendered_tasks(&app);
    let cells = row_cells(&buffer, content, 0);
    assert_eq!(cells.last().map(String::as_str), Some("…"), "{cells:?}");
    // Every column is occupied: the kept text fills width - 1 columns.
    let row: String = cells.concat();
    assert_eq!(row.chars().count(), content.width as usize, "{row:?}");
    // The border just past the content is intact: the row never spills.
    assert_eq!(buffer[(content.x + content.width, content.y)].symbol(), "│");
    // A short row that fits keeps its full text, with no ellipsis.
    let cells = row_cells(&buffer, content, 1);
    let row: String = cells.concat();
    assert!(row.contains("○ T1.2  short"), "{row:?}");
    assert!(!row.contains('…'), "{row:?}");
}

/// A wide character that would cross the row's width boundary is dropped
/// whole, never halved (SPEC section 13, T18.3).
#[test]
fn a_wide_character_at_the_row_boundary_is_dropped_whole() {
    // A long CJK description: each character is two columns wide, so the
    // row keeps whole characters up to width - 1 columns and ends in the
    // ellipsis without ever exceeding the content width.
    let tasks = format!("- [ ] T1.1: {}\n", "你".repeat(100));
    let app = support::app(&tasks, "", BTreeMap::new(), None);
    let (buffer, content) = rendered_tasks(&app);
    let cells = row_cells(&buffer, content, 0);
    let ellipsis = cells
        .iter()
        .position(|c| c.as_str() == "…")
        .expect("the row ends in an ellipsis");
    // Everything after the ellipsis inside the frame is blank, and the
    // border just past the content is intact: the row never spills.
    assert!(
        cells[ellipsis + 1..].iter().all(|c| c.trim().is_empty()),
        "{cells:?}"
    );
    assert_eq!(buffer[(content.x + content.width, content.y)].symbol(), "│");
    // The kept prefix is the 8-column mark and id plus whole two-column
    // characters: (width - 1 - 8) / 2 of them, no more, so a character that
    // would cross the boundary is dropped whole.
    let kept = cells[..ellipsis]
        .iter()
        .filter(|c| c.as_str() == "你")
        .count();
    let expected = (content.width as usize).saturating_sub(9) / 2;
    assert_eq!(kept, expected, "{cells:?}");
}

#[test]
fn running_with_streamed_output() {
    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(agent(AgentEvent::TextDelta {
        text: "I'll read the existing ".into(),
    }));
    app.apply(agent(AgentEvent::TextDelta {
        text: "code first.\nThen write the parser.".into(),
    }));
    app.apply(agent(AgentEvent::ToolUse {
        name: "Read".into(),
        input: "src/lib.rs".into(),
    }));
    app.apply(agent(AgentEvent::ToolResult {
        output: "pub mod task;".into(),
    }));
    app.apply(agent(AgentEvent::Usage(Usage {
        input_tokens: 50_000,
        context_window: 200_000,
        ..Usage::default()
    })));
    insta::assert_snapshot!(draw(&app, 80, 14));
}

#[test]
fn finished_task_is_ticked_and_logged() {
    let mut app = app();
    app.apply(EngineEvent::TasksChanged {
        tasks: task::parse(&TASKS.replace("[ ] T1.2", "[x] T1.2")),
    });
    app.apply(EngineEvent::TaskFinished {
        id: "T1.2".into(),
        outcome: TaskOutcome::Done,
        commit: Some("abc1234".into()),
    });
    assert_eq!(app.run.completed, 1);
    insta::assert_snapshot!(draw(&app, 80, 14));
}

#[test]
fn narrow_terminal_wraps_output() {
    let mut app = app();
    app.apply(agent(AgentEvent::Text {
        text: "a rather long line of agent output that must wrap in a narrow pane".into(),
    }));
    insta::assert_snapshot!(draw(&app, 40, 12));
}

#[test]
fn the_rail_holds_status_and_run_mode_and_the_status_line_only_the_buttons() {
    let mut app = app();
    let idle = draw(&app, 80, 14);
    // The merged status line (T86.1): the chips on the left, the hint
    // buttons right-aligned behind them. At 80 columns the idle line fits
    // whole; the shorter strip the m menu leaves (T128.1) right-aligns its
    // buttons, rendered through the shared modal button formatting
    // (T141.1).
    assert_eq!(
        idle.lines().last().unwrap().trim_start(),
        "[ Enter ] start  [ m ] menu"
    );
    assert!(!idle.contains("Waiting..."));
    // The rail is the first row and carries the status and the run mode; the
    // frames start right below it. At 14 rows the idle output frame is
    // collapsed to its one line, the task list expanded.
    assert!(
        idle.lines()
            .next()
            .unwrap()
            .starts_with("─ Stopped ─ sprint ─── [ R ] > [ P ] > [ B ] > [ R ]   [ D ] ─")
    );
    assert!(idle.lines().nth(1).unwrap().starts_with("─ Builder "));
    assert!(idle.lines().nth(2).unwrap().starts_with("┌ Tasks"));

    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(agent(AgentEvent::Usage(Usage {
        input_tokens: 50_000,
        context_window: 200_000,
        ..Usage::default()
    })));
    let running = draw(&app, 80, 14);
    let status = running.lines().last().unwrap();
    assert!(
        running
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Running ─ sprint"),
        "{running}"
    );
    assert!(!status.contains("builder"));
    assert!(!status.contains("context"));
}

/// The message frame (SPEC section 14, T20.1) exists only while a message
/// is set: with no message the layout cache records the zero rect, no
/// `Message` title is drawn and the frames keep every row.
#[test]
fn no_message_frame_without_a_message() {
    let app = app();
    let screen = draw(&app, 80, 14);
    assert_eq!(
        app.layout.message_area.get(),
        ratatui::layout::Rect::default()
    );
    assert!(!screen.contains("Message"), "{screen}");
}

/// A long message wraps inside the message frame to at most three text
/// lines, the last one ending in `…` when there is more (SPEC section 14,
/// T20.1); the frame sits directly below the task list and directly above
/// the button bar, which keeps its buttons. At 80x30 the view is roomy --
/// at 80x24 a message this long puts the view in the compact regime and
/// the frame collapses to its one line (T20.4), covered below.
#[test]
fn the_message_frame_wraps_to_three_lines_and_ends_in_an_ellipsis() {
    let mut app = app();
    // Six wrapped lines at the frame's 78-column text width.
    let message = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";
    app.status = Some(message.into());
    let buffer = draw_buffer_of(&app, 80, 30);
    let area = app.layout.message_area.get();
    // Three text rows plus the two border rows.
    assert_eq!(area.height, 5, "{area:?}");
    assert_eq!(area.width, 80, "{area:?}");
    // Directly below the task list, directly above the button bar.
    assert_eq!(app.layout.tasks_area.get().bottom(), area.y, "{area:?}");
    assert_eq!(area.bottom(), 29, "{area:?}");
    let row = |y: u16| -> String {
        (area.x..area.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    };
    assert!(row(area.y).contains("Message"), "{area:?}");
    // The first two text rows are plain wraps; the third ends in the
    // ellipsis because the text continues past it.
    assert!(!row(area.y + 1).contains('…'), "{area:?}");
    assert!(!row(area.y + 2).contains('…'), "{area:?}");
    assert!(row(area.y + 3).contains('…'), "{area:?}");
    // The button bar below keeps its buttons while the message shows.
    let bottom: String = (0..80).map(|x| buffer[(x, 29)].symbol()).collect();
    assert!(bottom.contains(" [ m ] menu"), "{bottom}");
}

/// A short message that fits one line takes a three-row frame (one text
/// row plus its borders), and clearing the message gives the rows back to
/// the frames (SPEC section 14, T20.1).
#[test]
fn a_short_message_takes_three_rows_and_clearing_gives_them_back() {
    let mut app = app();
    draw(&app, 80, 24);
    let tasks_without = app.layout.tasks_area.get();
    app.status = Some("A short notice.".into());
    draw(&app, 80, 24);
    let area = app.layout.message_area.get();
    assert_eq!(area.height, 3, "{area:?}");
    assert_eq!(app.layout.tasks_area.get().bottom(), area.y, "{area:?}");
    assert!(
        app.layout.tasks_area.get().height < tasks_without.height,
        "the task list gives up the message's rows"
    );
    app.status = None;
    draw(&app, 80, 24);
    assert_eq!(
        app.layout.message_area.get(),
        ratatui::layout::Rect::default()
    );
    assert_eq!(app.layout.tasks_area.get(), tasks_without);
}

/// Tiny terminals never panic with a message showing (SPEC section 14,
/// T20.1): the frame collapses to a single borderless line when the rows
/// run out, and to nothing when even that row is needed elsewhere.
#[test]
fn the_message_frame_survives_tiny_terminals() {
    let mut app = app();
    app.status = Some("one two three four five six seven eight nine ten".into());
    for (width, height) in [
        (80, 24),
        (40, 10),
        (20, 6),
        (10, 4),
        (10, 3),
        (6, 2),
        (3, 1),
    ] {
        let buffer = draw_buffer_of(&app, width, height);
        let area = app.layout.message_area.get();
        assert!(
            area.right() <= width && area.bottom() <= height,
            "the message frame stays on screen at {width}x{height}: {area:?}"
        );
        // Whatever the size, the button bar's row is the last one and the
        // draw produced exactly width x height cells.
        assert_eq!(buffer.area().width, width);
        assert_eq!(buffer.area().height, height);
        // The focused frame takes the room for the whole text (T20.3); the
        // same sizes must not panic or overflow either.
        app.focus = FrameFocus::Message;
        let buffer = draw_buffer_of(&app, width, height);
        let area = app.layout.message_area.get();
        assert!(
            area.right() <= width && area.bottom() <= height,
            "the focused message frame stays on screen at {width}x{height}: {area:?}"
        );
        assert_eq!(buffer.area().width, width);
        assert_eq!(buffer.area().height, height);
        app.focus = FrameFocus::Tasks;
    }
}

/// The message frame's `[x]` button (SPEC section 14, T20.2) is drawn in
/// the frame's top-right corner, and the recorded hit rect agrees with the
/// drawn button by construction.
#[test]
fn the_message_frame_draws_its_close_button_in_the_top_right_corner() {
    let mut app = app();
    app.status = Some("A short notice.".into());
    let buffer = draw_buffer_of(&app, 80, 24);
    let area = app.layout.message_area.get();
    let close = app.layout.message_close.get();
    // On the frame's title row, inside its top-right corner.
    assert_eq!(close.y, area.y, "{close:?} in {area:?}");
    assert_eq!(close.height, 1, "{close:?}");
    assert!(close.right() < area.right(), "{close:?} in {area:?}");
    assert!(close.x > area.x, "{close:?} in {area:?}");
    // The rect's columns spell the drawn button.
    let drawn: String = (close.x..close.right())
        .map(|x| buffer[(x, close.y)].symbol())
        .collect();
    assert_eq!(drawn, " [ x ] ", "{drawn:?}");
    let title_row: String = (area.x..area.right())
        .map(|x| buffer[(x, area.y)].symbol())
        .collect();
    assert!(title_row.starts_with("┌ Message "), "{title_row}");
    assert!(title_row.ends_with("[ x ] ┐"), "{title_row}");
}

/// Clicking the message frame's `[x]` button (SPEC section 14, T20.2) hides
/// the message and changes no other state -- the focus, the run flags and
/// the open modals stay as they were -- and assigning the same text again
/// shows the frame again, because hiding is clearing.
#[test]
fn the_message_close_button_hides_the_message_and_the_next_one_shows_it_again() {
    let mut app = app();
    app.status = Some("A short notice.".into());
    draw(&app, 80, 24);
    let close = app.layout.message_close.get();
    assert!(close.width > 0, "the button is drawn: {close:?}");
    // The state the click must not touch.
    let focus = app.focus;
    let stopping = app.run.stopping;
    let phase = app.run.phase;
    let modals = app.open_modals();
    let action = app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        close.x + 1,
        close.y,
    ));
    assert_eq!(action, patok_tui::Action::None);
    assert_eq!(app.status, None, "the click hides the message");
    assert_eq!(app.focus, focus, "the focus is unchanged");
    assert_eq!(app.run.stopping, stopping, "the run flags are unchanged");
    assert_eq!(app.run.phase, phase, "the run flags are unchanged");
    assert_eq!(app.open_modals(), modals, "no modal opened or closed");
    // The next render records no frame and no button, and draws neither.
    let screen = draw(&app, 80, 24);
    assert_eq!(
        app.layout.message_area.get(),
        ratatui::layout::Rect::default()
    );
    assert_eq!(
        app.layout.message_close.get(),
        ratatui::layout::Rect::default()
    );
    assert!(!screen.contains("Message"), "{screen}");
    assert!(!screen.contains("A short notice."), "{screen}");
    // Assigning the same text shows the frame again, button included.
    app.status = Some("A short notice.".into());
    let screen = draw(&app, 80, 24);
    assert!(app.layout.message_area.get().height > 0);
    assert!(app.layout.message_close.get().width > 0);
    assert!(screen.contains("┌ Message "), "{screen}");
    assert!(screen.contains("A short notice."), "{screen}");
}

/// A click inside the message frame but off the `[x]` button hides nothing
/// (T20.2): the button is the frame's only hide control, and it is a mouse
/// button, not a key binding.
#[test]
fn a_click_inside_the_message_frame_off_the_button_hides_nothing() {
    let mut app = app();
    app.status = Some("A short notice.".into());
    draw(&app, 80, 24);
    let area = app.layout.message_area.get();
    // The text row, on the far left, away from the button.
    let action = app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.x + 2,
        area.y + 1,
    ));
    assert_eq!(action, patok_tui::Action::None);
    assert_eq!(app.status.as_deref(), Some("A short notice."));
}

/// The one-row fallback a tiny terminal picks puts `[ x ]` at the line's
/// right end with the text shortened before it, and the button hides the
/// message there too (T20.2).
#[test]
fn the_one_row_message_line_carries_the_close_button_at_its_right_end() {
    let mut app = app();
    app.status = Some("one two three four five six seven eight nine ten".into());
    let buffer = draw_buffer_of(&app, 20, 6);
    let area = app.layout.message_area.get();
    assert_eq!(area.height, 1, "{area:?}");
    let close = app.layout.message_close.get();
    assert_eq!(close.width, 5, "{close:?}");
    assert_eq!(close.y, area.y, "{close:?} in {area:?}");
    let drawn: String = (close.x..close.right())
        .map(|x| buffer[(x, close.y)].symbol())
        .collect();
    assert_eq!(drawn, "[ x ]", "{drawn:?}");
    // The text never runs under the button.
    let text: String = (area.x..close.x)
        .map(|x| buffer[(x, area.y)].symbol())
        .collect();
    assert!(!text.contains("[ x ]"), "{text:?}");
    // The button hides the message like the framed one.
    let action = app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        close.x + 1,
        close.y,
    ));
    assert_eq!(action, patok_tui::Action::None);
    assert_eq!(app.status, None, "the click hides the message");
}

/// Tab cycles the frame focus (SPEC section 14, T20.3): output, tasks and --
/// while a message is visible -- the message frame; without a message it
/// stays the two-way output/tasks switch.
#[test]
fn tab_cycles_output_tasks_and_message_while_a_message_is_visible() {
    let mut app = app();
    // Without a message: the two-way switch.
    assert_eq!(app.focus, FrameFocus::Tasks);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Output);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Tasks);
    // With a message: Tasks -> Message -> Output -> Tasks.
    app.status = Some("A short notice.".into());
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Message);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Output);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Tasks);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Message);
    // Hiding the message takes it out of the cycle again.
    app.status = None;
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Output);
}

/// A click inside the message frame focuses it (SPEC section 14, T20.3),
/// like a click inside the other frames, and hides nothing; a click on the
/// output frame takes the focus back.
#[test]
fn a_click_inside_the_message_frame_focuses_it() {
    let mut app = app();
    app.status = Some("A short notice.".into());
    draw(&app, 80, 24);
    let area = app.layout.message_area.get();
    assert!(area.height >= 3, "{area:?}");
    // The text row's left end, off the [x] button on the title row.
    let action = app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.x + 2,
        area.y + 1,
    ));
    assert_eq!(action, Action::None);
    assert_eq!(app.focus, FrameFocus::Message);
    assert_eq!(
        app.status.as_deref(),
        Some("A short notice."),
        "the click hides nothing"
    );
    // With the message focused, `d` stays detach, as with the output focus
    // (T20.3), and the wheel over the frame scrolls nothing.
    assert_eq!(press(&mut app, KeyCode::Char('d')), Action::Detach);
    assert_eq!(app.focus, FrameFocus::Message);
    let scroll = app.scroll;
    app.on_mouse(mouse(MouseEventKind::ScrollDown, area.x + 2, area.y + 1));
    assert_eq!(app.scroll, scroll, "the message frame does not scroll");
    // A click on the output frame takes the focus back.
    let output = app.layout.output_area.get();
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        output.x + 2,
        output.y + 1,
    ));
    assert_eq!(app.focus, FrameFocus::Output);
}

/// A new message never takes the focus (SPEC section 14, T20.3): assigning
/// `status` moves nothing, and neither a key dispatch nor an event
/// application moves the focus towards the message frame.
#[test]
fn a_new_message_never_takes_the_focus() {
    let mut app = app();
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Output);
    app.status = Some("A short notice.".into());
    assert_eq!(app.focus, FrameFocus::Output, "assigning moves nothing");
    press(&mut app, KeyCode::End);
    assert_eq!(
        app.focus,
        FrameFocus::Output,
        "a key dispatch moves nothing"
    );
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: String::new(),
    });
    assert_eq!(app.focus, FrameFocus::Output, "an event moves nothing");
    // A second message while the message frame holds the focus keeps it
    // there and leaves the return frame untouched.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Message);
    let return_frame = app.message_return;
    app.status = Some("A newer notice.".into());
    assert_eq!(app.focus, FrameFocus::Message);
    assert_eq!(app.message_return, return_frame);
}

/// When a focused message frame disappears, the focus returns to the frame
/// that held it before (SPEC section 14, T20.3): after the `[x]` click,
/// after Enter clears the message and after the planning run it describes
/// ends.
#[test]
fn the_focus_returns_to_the_previous_frame_when_the_message_frame_disappears() {
    // After [x]: tab into the message from the task list, then click.
    let mut hidden = app();
    hidden.status = Some("A short notice.".into());
    press(&mut hidden, KeyCode::Tab);
    assert_eq!(hidden.focus, FrameFocus::Message);
    draw(&hidden, 80, 24);
    let close = hidden.layout.message_close.get();
    hidden.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        close.x + 1,
        close.y,
    ));
    assert_eq!(hidden.status, None);
    assert_eq!(
        hidden.focus,
        FrameFocus::Tasks,
        "the focus returns after [x]"
    );

    // After Enter: click into the message from the output frame, then
    // press Enter, which clears the message on its way to the build start.
    let mut entered = app();
    press(&mut entered, KeyCode::Tab);
    assert_eq!(entered.focus, FrameFocus::Output);
    entered.status = Some("A short notice.".into());
    draw(&entered, 80, 24);
    let area = entered.layout.message_area.get();
    entered.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.x + 2,
        area.y + 1,
    ));
    assert_eq!(entered.focus, FrameFocus::Message);
    assert_eq!(entered.message_return, FrameFocus::Output);
    assert_eq!(press(&mut entered, KeyCode::Enter), Action::StartBuild);
    assert_eq!(entered.status, None, "Enter cleared the message");
    assert_eq!(
        entered.focus,
        FrameFocus::Output,
        "the focus returns after Enter"
    );

    // After the planning end: the PlanningChanged event clears the message
    // and flips the engine back to idle.
    let mut planned = app();
    planned.apply(EngineEvent::PlanningChanged { planning: true });
    assert_eq!(planned.focus, FrameFocus::Output);
    planned.status = Some("The planner is already running.".into());
    press(&mut planned, KeyCode::Tab);
    press(&mut planned, KeyCode::Tab);
    assert_eq!(planned.focus, FrameFocus::Message);
    planned.apply(EngineEvent::PlanningChanged { planning: false });
    assert_eq!(planned.status, None, "the planning end clears the message");
    assert_eq!(
        planned.focus,
        FrameFocus::Tasks,
        "the focus returns after the planning end"
    );
}

/// Opening and closing a window keeps the message (SPEC section 14, T20.5):
/// a preset message survives the menu, settings, theme, stop dialog,
/// interactive picker, add dialog, edit dialog, delete confirmation and task
/// reader, each opened and closed by key, and the menu's entries too. The
/// message stays until it is hidden, replaced or what it describes ends.
#[test]
fn a_message_survives_opening_and_closing_windows_by_key() {
    const NOTICE: &str = "A short notice.";
    fn noticed() -> App {
        let mut app = app();
        app.status = Some(NOTICE.into());
        app
    }
    fn kept(app: &App) -> bool {
        app.status.as_deref() == Some(NOTICE)
    }

    // The m menu, opened and closed with its own keys.
    let mut app = noticed();
    press(&mut app, KeyCode::Char('m'));
    assert!(app.menu_open());
    assert!(kept(&app));
    press(&mut app, KeyCode::Esc);
    assert!(!app.menu_open());
    assert!(kept(&app));

    // The menu's entries open their windows without clearing the message
    // either: Interactive (the first row), Settings and Theme.
    for (downs, open) in [
        (0, App::picker_open as fn(&App) -> bool),
        (1, App::settings_open),
        (2, App::theme_open),
    ] {
        let mut app = noticed();
        press(&mut app, KeyCode::Char('m'));
        for _ in 0..downs {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Enter);
        assert!(open(&app), "menu entry {downs} opens its window");
        assert!(kept(&app));
        press(&mut app, KeyCode::Esc);
        assert!(!open(&app));
        assert!(kept(&app));
    }

    // The settings overlay (?), the theme picker (t) and the interactive
    // picker (I), each opened and closed by its own key.
    for (key, open) in [
        (KeyCode::Char('?'), App::settings_open as fn(&App) -> bool),
        (KeyCode::Char('t'), App::theme_open),
        (KeyCode::Char('I'), App::picker_open),
    ] {
        let mut app = noticed();
        press(&mut app, key);
        assert!(open(&app));
        assert!(kept(&app));
        press(&mut app, KeyCode::Esc);
        assert!(!open(&app));
        assert!(kept(&app));
    }

    // The stop dialog (Esc while a build runs), opened and closed by Esc.
    let mut app = noticed();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    press(&mut app, KeyCode::Esc);
    assert!(app.stop_open());
    assert!(kept(&app));
    press(&mut app, KeyCode::Esc);
    assert!(!app.stop_open());
    assert!(kept(&app));

    // The task-list windows -- the add dialog (a), the edit dialog (e), the
    // delete confirmation (d) and the reader (Space) -- from the default
    // Tasks focus with the cursor on the pending T1.2 row.
    let mut app = noticed();
    press(&mut app, KeyCode::Char('a'));
    assert!(app.dialog_open());
    assert!(kept(&app));
    press(&mut app, KeyCode::Esc);
    assert!(!app.dialog_open());
    assert!(kept(&app));

    let mut app = noticed();
    app.task_cursor = Some(1);
    press(&mut app, KeyCode::Char('e'));
    assert!(app.dialog_open());
    assert!(kept(&app));
    press(&mut app, KeyCode::Esc);
    assert!(!app.dialog_open());
    assert!(kept(&app));

    let mut app = noticed();
    app.task_cursor = Some(1);
    press(&mut app, KeyCode::Char('d'));
    assert!(app.delete_open());
    assert!(kept(&app));
    press(&mut app, KeyCode::Esc);
    assert!(!app.delete_open());
    assert!(kept(&app));

    let mut app = noticed();
    app.task_cursor = Some(1);
    press(&mut app, KeyCode::Char(' '));
    assert!(app.open_modals().contains(&patok_tui::Modal::Reader));
    assert!(kept(&app));
    press(&mut app, KeyCode::Esc);
    assert!(!app.open_modals().contains(&patok_tui::Modal::Reader));
    assert!(kept(&app));
}

/// A state flip while a focused message still shows keeps the focus on the
/// message frame and moves the return frame to the state's frame (T20.3),
/// so a later disappearance lands on the current state's frame.
#[test]
fn a_state_flip_keeps_the_message_focus_and_moves_the_return_frame() {
    let mut app = app();
    app.status = Some("A short notice.".into());
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Message);
    assert_eq!(app.message_return, FrameFocus::Tasks);
    app.apply(EngineEvent::PlanningChanged { planning: true });
    assert_eq!(app.focus, FrameFocus::Message, "the flip keeps the focus");
    assert_eq!(
        app.message_return,
        FrameFocus::Output,
        "the return frame follows the state"
    );
    // When the message then disappears, the focus lands on the state's frame.
    app.status = None;
    app.settle_focus();
    assert_eq!(app.focus, FrameFocus::Output);
}

/// The focused message frame takes the room for the whole text (SPEC
/// section 14, T20.3): a long message the unfocused frame cuts at three
/// lines shows in full when focused, and still ends in `…` when even the
/// focused frame cannot hold it. At 80x30 the view is roomy -- at 80x24 a
/// message this long is the compact view, where focusing opens the frame
/// to all the free space instead (T20.4), covered below.
#[test]
fn the_focused_message_frame_shows_the_whole_text() {
    let mut fit = app();
    // Five or six wrapped lines at the frame's 78-column text width.
    let message = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";
    fit.status = Some(message.into());
    draw(&fit, 80, 30);
    let unfocused = fit.layout.message_area.get();
    assert_eq!(
        unfocused.height, 5,
        "three text lines plus borders: {unfocused:?}"
    );
    // Tab into the message: Tasks -> Message.
    press(&mut fit, KeyCode::Tab);
    assert_eq!(fit.focus, FrameFocus::Message);
    let buffer = draw_buffer_of(&fit, 80, 30);
    let area = fit.layout.message_area.get();
    assert!(
        area.height > unfocused.height,
        "the focused frame grows: {area:?} vs {unfocused:?}"
    );
    // Every wrapped line of the text appears inside the frame, with no
    // ellipsis: the whole text fits.
    let text: String = (area.y + 1..area.bottom() - 1)
        .map(|y| {
            (area.x + 1..area.right() - 1)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("twenty"), "the tail shows: {text:?}");
    assert!(!text.contains('…'), "nothing is cut off: {text:?}");
    // A message too long even for the focused frame still ends in `…`.
    let mut huge = app();
    huge.status = Some(message.repeat(8));
    press(&mut huge, KeyCode::Tab);
    assert_eq!(huge.focus, FrameFocus::Message);
    let buffer = draw_buffer_of(&huge, 80, 30);
    let area = huge.layout.message_area.get();
    let last: String = (area.x + 1..area.right() - 1)
        .map(|x| buffer[(x, area.bottom() - 2)].symbol())
        .collect();
    assert!(last.contains('…'), "the focused frame still cuts: {last:?}");
}

/// A message long enough to wrap past three lines at the frame's
/// 78-column text width, for the compact-view tests (T20.4).
const LONG_MESSAGE: &str = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";

/// The compact view (SPEC section 14, T20.4): when the frames collapse to
/// single lines, the unfocused message frame is one rule line with the
/// start of the text and the `[x]` button at its right end. At 80x24 a
/// message longer than one wrapped line puts the view in the compact
/// regime -- the frames would collapse under its full five-row height --
/// while a one-line message still gets its three-row frame.
#[test]
fn the_compact_view_collapses_the_unfocused_message_to_one_line() {
    let mut messaged = app();
    messaged.status = Some(LONG_MESSAGE.into());
    let buffer = draw_buffer_of(&messaged, 80, 24);
    let area = messaged.layout.message_area.get();
    assert_eq!(area.height, 1, "{area:?}");
    // One borderless rule line: the text's start, ellipsized, then the
    // button at the right end.
    let line: String = (area.x..area.right())
        .map(|x| buffer[(x, area.y)].symbol())
        .collect();
    assert!(line.starts_with("─ one two three four"), "{line:?}");
    assert!(line.contains('…'), "{line:?}");
    assert!(line.ends_with("─ [ x ] ─"), "{line:?}");
    assert_eq!(line.chars().count(), 80, "{line:?}");
    assert!(!line.contains('│'), "{line:?}");
    // The button's hit rect is the line's right end.
    let close = messaged.layout.message_close.get();
    assert_eq!(close.y, area.y, "{close:?} in {area:?}");
    assert_eq!(close.width, 5, "{close:?}");
    assert_eq!(close.right(), area.right() - 2, "{close:?} in {area:?}");
    // The frames above still collapse: the unfocused output frame is one
    // line, the focused task list takes the rest.
    assert_eq!(messaged.layout.output_area.get().height, 1);
    assert_eq!(messaged.layout.tasks_area.get().height, 20);
    // A one-line message at the same size is not compact: three frame rows
    // beside it stay roomy.
    let mut short = app();
    short.status = Some("A short notice.".into());
    draw(&short, 80, 24);
    assert_eq!(short.layout.message_area.get().height, 3);
}

/// Clicking the compact message line, off its `[x]` button, opens the
/// frame (SPEC section 14, T20.4): the focused message takes all the free
/// space and the output and task frames collapse to one line each.
#[test]
fn clicking_the_compact_message_line_opens_the_frame() {
    let mut app = app();
    app.status = Some(LONG_MESSAGE.into());
    draw(&app, 80, 24);
    let area = app.layout.message_area.get();
    assert_eq!(area.height, 1, "{area:?}");
    // The line's left end, far from the button at the right end.
    let action = app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.x + 2,
        area.y,
    ));
    assert_eq!(action, Action::None);
    assert_eq!(app.focus, FrameFocus::Message);
    assert_eq!(
        app.status.as_deref(),
        Some(LONG_MESSAGE),
        "the click hides nothing"
    );
    draw(&app, 80, 24);
    // The opened frame takes all the free space (avail - 2 = 20 rows);
    // both other frames are single lines.
    assert_eq!(app.layout.message_area.get().height, 20);
    assert_eq!(app.layout.output_area.get().height, 1);
    assert_eq!(app.layout.tasks_area.get().height, 1);
}

/// Tabbing to the compact message line opens it the same way a click does
/// (SPEC section 14, T20.4), and tabbing away collapses it back to its
/// line.
#[test]
fn tabbing_to_the_compact_message_line_opens_it() {
    let mut app = app();
    app.status = Some(LONG_MESSAGE.into());
    draw(&app, 80, 24);
    assert_eq!(app.focus, FrameFocus::Tasks);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Message);
    draw(&app, 80, 24);
    assert_eq!(app.layout.message_area.get().height, 20);
    assert_eq!(app.layout.output_area.get().height, 1);
    assert_eq!(app.layout.tasks_area.get().height, 1);
    // Tab on to the output frame: the message collapses back to its line.
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, FrameFocus::Output);
    draw(&app, 80, 24);
    assert_eq!(app.layout.message_area.get().height, 1);
    assert_eq!(app.layout.output_area.get().height, 20);
    assert_eq!(app.layout.tasks_area.get().height, 1);
}

/// A frame left with a single row is drawn as its collapsed line whatever
/// the layout focus says (T20.3/T20.4): with the message frame focused both
/// the output and the task frames get one row each, and neither may render
/// as a bordered block squashed into that row -- the full task path would
/// also rewrite the stored follow position, so the task list's scrolled view
/// must survive the opened message untouched.
#[test]
fn one_row_frames_draw_as_collapsed_lines_and_keep_the_task_view() {
    // A queue long enough to scroll at 80x24.
    let mut queue = String::new();
    for n in 1..=40 {
        queue.push_str(&format!("- [ ] T9.{n}: pending thing {n}\n"));
    }
    let mut app = support::app(&queue, "", BTreeMap::new(), None);
    // The task list's content rows as drawn, for the view comparisons.
    let visible_rows = |app: &App| {
        let buffer = draw_buffer_of(app, 80, 24);
        let content = app.layout.task_rows.get();
        (content.y..content.bottom())
            .map(|y| {
                (content.x..content.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };
    // The drawn row at `area`'s line must be the collapsed rule line, not a
    // squashed bordered block.
    let check_line = |app: &App, area: ratatui::layout::Rect, arrow: &str| {
        let screen = draw(app, 80, 24);
        let line = screen.lines().nth(usize::from(area.y)).unwrap();
        assert!(line.starts_with("─ "), "{line:?}");
        assert!(line.ends_with(&format!("─ [ {arrow} ] ─")), "{line:?}");
        assert!(!line.contains('┌') && !line.contains('│'), "{line:?}");
    };
    // No message, the task list focused: scroll the cursor down the queue.
    draw(&app, 80, 24);
    for _ in 0..15 {
        press(&mut app, KeyCode::Down);
    }
    draw(&app, 80, 24);
    let follow = app.layout.task_follow.get();
    let rows = visible_rows(&app);
    assert!(follow > 0, "the list scrolled: follow = {follow}");

    // The focused message takes all the free rows, leaving one row each for
    // the output and task frames, with the layout focus on the task list.
    app.status = Some(LONG_MESSAGE.into());
    app.focus = FrameFocus::Message;
    app.message_return = FrameFocus::Tasks;
    draw(&app, 80, 24);
    let output = app.layout.output_area.get();
    let tasks = app.layout.tasks_area.get();
    assert_eq!(output.height, 1, "{output:?}");
    assert_eq!(tasks.height, 1, "{tasks:?}");
    check_line(&app, output, "↓");
    check_line(&app, tasks, "↑");

    // The same one-row split with the layout focus on the output frame.
    app.message_return = FrameFocus::Output;
    draw(&app, 80, 24);
    let output = app.layout.output_area.get();
    let tasks = app.layout.tasks_area.get();
    assert_eq!(output.height, 1, "{output:?}");
    assert_eq!(tasks.height, 1, "{tasks:?}");
    check_line(&app, output, "↓");
    check_line(&app, tasks, "↑");

    // Closing the message restores the task list's exact view: the collapsed
    // draws moved neither the follow position nor the visible rows.
    app.status = None;
    app.focus = FrameFocus::Tasks;
    draw(&app, 80, 24);
    assert_eq!(app.layout.task_follow.get(), follow);
    assert_eq!(visible_rows(&app), rows);
}

/// The `[x]` button on the compact line hides the message and changes no
/// other state (SPEC section 14, T20.4) -- the focus stays where it was.
#[test]
fn the_compact_line_close_button_hides_the_message() {
    let mut app = app();
    app.status = Some(LONG_MESSAGE.into());
    draw(&app, 80, 24);
    let close = app.layout.message_close.get();
    assert_eq!(close.width, 5, "{close:?}");
    let focus = app.focus;
    let action = app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        close.x + 1,
        close.y,
    ));
    assert_eq!(action, Action::None);
    assert_eq!(app.status, None, "the click hides the message");
    assert_eq!(app.focus, focus, "the focus is unchanged");
    let screen = draw(&app, 80, 24);
    assert_eq!(
        app.layout.message_area.get(),
        ratatui::layout::Rect::default()
    );
    assert_eq!(
        app.layout.message_close.get(),
        ratatui::layout::Rect::default()
    );
    assert!(!screen.contains("one two three four"), "{screen}");
}

/// The compact decision sits at the height where the frames would collapse
/// under the message's full unfocused height (SPEC section 14, T20.4), and
/// it does not depend on the focus: with a message needing five rows, 23
/// frame rows (18 beside the message) collapse it to one line while 24
/// (19 beside) keep the framed three-line form; a one-line message
/// collapses one row earlier, at 21 frame rows.
#[test]
fn the_compact_threshold_sits_at_the_frames_collapse_height() {
    let mut messaged = app();
    messaged.status = Some(LONG_MESSAGE.into());
    // 80x25: 23 frame rows, 18 beside the message's full 5 -- compact.
    draw(&messaged, 80, 25);
    assert_eq!(messaged.layout.message_area.get().height, 1);
    // 80x26: 24 frame rows, 19 beside -- roomy, the framed form returns.
    draw(&messaged, 80, 26);
    assert_eq!(messaged.layout.message_area.get().height, 5);
    // The decision is focus-independent: focusing at 80x25 opens the frame
    // to all the free space without flipping the view out of compact...
    messaged.focus = FrameFocus::Message;
    messaged.message_return = FrameFocus::Tasks;
    draw(&messaged, 80, 25);
    assert_eq!(messaged.layout.message_area.get().height, 21);
    assert_eq!(messaged.layout.output_area.get().height, 1);
    assert_eq!(messaged.layout.tasks_area.get().height, 1);
    // ...and returning the focus to the task list brings the one-line form
    // back at the same size.
    messaged.focus = FrameFocus::Tasks;
    draw(&messaged, 80, 25);
    assert_eq!(messaged.layout.message_area.get().height, 1);
    // A one-line message (full height 3) collapses one row earlier:
    // compact at 80x22 (17 rows beside), roomy at 80x24 (19 beside).
    let mut short = app();
    short.status = Some("A short notice.".into());
    draw(&short, 80, 22);
    assert_eq!(short.layout.message_area.get().height, 1);
    draw(&short, 80, 24);
    assert_eq!(short.layout.message_area.get().height, 3);
}

#[test]
fn header_and_frame_title_show_the_active_agent_of_the_plan_stage() {
    let mut app = app();
    app.run.provider = "claude".into();
    app.run.model = "claude-sonnet-5.5".into();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(EngineEvent::AgentChanged {
        agent: "planner".into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Thinking {
        text: "## Plan\nRead `task.rs` first.".into(),
    }));
    let planner_screen = draw(&app, 80, 14);
    assert!(
        planner_screen
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Running ─ sprint")
    );
    assert!(planner_screen.contains(" Planner | Claude Code - claude-sonnet-5.5 "));
    // The plan output keeps its markdown rendering.
    assert!(planner_screen.contains("Plan"));
    assert!(planner_screen.contains("Read task.rs first."));
    insta::assert_snapshot!(planner_screen);

    app.apply(EngineEvent::AgentChanged {
        agent: "builder".into(),
        started_ms: 0,
    });
    let builder_screen = draw(&app, 80, 14);
    assert!(
        builder_screen
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Running ─ sprint")
    );
    assert!(builder_screen.contains(" Builder | Claude Code - claude-sonnet-5.5 "));
    insta::assert_snapshot!(builder_screen);
}

/// The research stage surfaces in the shell like the plan stage (T68.1): the
/// status line's chips and the output frame title show the research agent with the provider
/// and model while the session runs.
#[test]
fn header_and_frame_title_show_the_research_agent_of_the_research_stage() {
    let mut app = app();
    app.run.provider = "claude".into();
    app.run.model = "claude-sonnet-5.5".into();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(EngineEvent::AgentChanged {
        agent: "research".into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Thinking {
        text: "## Investigation\nWhat does the parser do today?".into(),
    }));
    let screen = draw(&app, 80, 14);
    assert!(
        screen
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Running ─ sprint")
    );
    assert!(screen.contains(" Research | Claude Code - claude-sonnet-5.5 "));
    assert!(screen.contains("What does the parser do today?"));
    insta::assert_snapshot!(screen);
}

/// The review stage surfaces in the shell like the plan stage (T70.1): the
/// status line's chips and the output frame title show the reviewer agent with the
/// provider and model while the session runs.
#[test]
fn header_and_frame_title_show_the_reviewer_agent_of_the_review_stage() {
    let mut app = app();
    app.run.provider = "claude".into();
    app.run.model = "claude-sonnet-5.5".into();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(EngineEvent::AgentChanged {
        agent: "builder".into(),
        started_ms: 0,
    });
    app.apply(EngineEvent::AgentChanged {
        agent: "reviewer".into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Thinking {
        text: "## Review\nVerifying the builder's claims.".into(),
    }));
    let screen = draw(&app, 80, 14);
    assert!(
        screen
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Running ─ sprint")
    );
    assert!(screen.contains(" Reviewer | Claude Code - claude-sonnet-5.5 "));
    assert!(screen.contains("Verifying the builder's claims."));
    insta::assert_snapshot!(screen);
}

/// A reviewer session that runs on another provider than the configured one
/// (a claude reviewer provider under a vibe provider, T81.1) titles the output
/// frame with that provider and the reviewer model from its starting event on:
/// the configured provider never silently stands in. The configured pair comes
/// back when the session ends, and a builder session keeps its own pair.
#[test]
fn a_reviewer_session_started_switches_the_frame_title_to_its_provider_and_model() {
    let mut app = app();
    app.run.provider = "vibe".into();
    app.run.config_provider = app.run.provider.clone();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(EngineEvent::AgentStarted {
        agent: "reviewer".into(),
        provider: "claude".into(),
        model: Some("opus".into()),
        prompt: String::new(),
        slot: None,
    });
    app.apply(EngineEvent::AgentChanged {
        agent: "reviewer".into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Thinking {
        text: "## Review\nVerifying the builder's claims.".into(),
    }));
    let screen = draw(&app, 80, 14);
    assert!(
        screen.contains(" Reviewer | Claude Code - opus "),
        "{screen}"
    );
    assert!(!screen.contains("Vibe"), "{screen}");
    insta::assert_snapshot!(screen);

    // The session ends: the title returns to the configured provider, never
    // keeping the reviewer's provider or model.
    app.apply(EngineEvent::AgentFinished {
        agent: "reviewer".into(),
        outcome: SessionOutcome::Finished,
        duration_ms: 45_000,
        slot: None,
    });
    let screen = draw(&app, 80, 14);
    assert!(!screen.contains("Claude Code - opus"), "{screen}");
    assert!(screen.contains(" Reviewer | Vibe "), "{screen}");

    // A builder session still shows its own provider and model.
    app.apply(EngineEvent::AgentStarted {
        agent: "builder".into(),
        provider: "vibe".into(),
        model: Some("mistral-small".into()),
        prompt: String::new(),
        slot: None,
    });
    app.apply(EngineEvent::AgentChanged {
        agent: "builder".into(),
        started_ms: 0,
    });
    let screen = draw(&app, 80, 14);
    assert!(
        screen.contains(" Builder | Vibe - mistral-small "),
        "{screen}"
    );
}

#[test]
fn replayed_events_set_the_active_agent() {
    let snapshot = snapshot(TASKS)
        .project_dir("/p")
        .phase(Phase::Running)
        .current_task("T1.2")
        .recent(vec![
            EngineEvent::AgentChanged {
                agent: "planner".into(),
                started_ms: 0,
            },
            agent(AgentEvent::Text {
                text: "planning".into(),
            }),
        ])
        .build();
    let app = App::new(snapshot, "0.1.0".into());
    assert_eq!(app.run.agent, "planner");
    assert!(
        draw(&app, 80, 12)
            .lines()
            .nth(1)
            .unwrap()
            .contains("┌ Planner")
    );
}

#[test]
fn the_status_line_drops_whole_buttons_from_the_tail_when_narrow() {
    // 60 columns keep every hint button: the secondary hints moved behind the
    // m menu (T128.1), so the buttons that remain -- the idle Enter button,
    // and the menu button -- fit whole,
    // right-aligned.
    let screen = draw(&app(), 60, 12);
    let status = screen.lines().last().unwrap();
    assert_eq!(status.trim_start(), "[ Enter ] start  [ m ] menu");
    assert_eq!(status.chars().count(), 59);
    assert!(!status.contains(" detach"), "{status}");
    assert!(!status.contains(" quit"), "{status}");
    // 29 columns fit the Enter and m buttons exactly.
    let screen = draw(&app(), 29, 12);
    assert_eq!(
        screen.lines().last().unwrap(),
        " [ Enter ] start  [ m ] menu"
    );
    // 28 columns fit only the Enter button whole: the m button drops whole
    // from the tail (T141.1), no half-cut ` [ m` fragment stays behind and
    // the menu chip's rect goes zero.
    let narrow_app = app();
    let mut terminal = Terminal::new(TestBackend::new(28, 12)).unwrap();
    terminal.draw(|frame| render(frame, &narrow_app)).unwrap();
    let status: String = (0..28)
        .map(|x| terminal.backend().buffer()[(x, 11)].symbol())
        .collect::<String>()
        .trim_end()
        .to_string();
    assert_eq!(status.trim_start(), "[ Enter ] start");
    assert!(!status.contains(" [ m"), "{status}");
    assert_eq!(
        narrow_app.layout.menu_chip.get(),
        ratatui::layout::Rect::default()
    );
    // Nothing fits in 10 columns: the line stays blank.
    let screen = draw(&app(), 10, 12);
    assert!(
        !screen.contains("Enter") && !screen.contains("menu"),
        "{screen}"
    );
}

/// The rail picks its detail from the terminal width alone, at the widths
/// each line's natural width marks.
#[test]
fn the_rail_follows_the_terminal_width() {
    let first = |width: u16| draw(&app(), width, 12).lines().next().unwrap().to_string();
    // Names: from 98 columns up.
    for width in [98, 140] {
        let line = first(width);
        assert!(
            line.contains("[ Research ] > [ Plan ] > [ Build ] > [ Review ]   [ Discover ]"),
            "{line}"
        );
        assert_eq!(line.chars().count(), usize::from(width));
    }
    // Brackets: from 72 columns up to 97.
    for width in [72, 97] {
        let line = first(width);
        assert!(
            line.contains("[ R ] > [ P ] > [ B ] > [ R ]   [ D ]"),
            "{line}"
        );
        assert!(!line.contains("Research"), "{line}");
        assert!(line.contains("─ sprint ─"), "{line}");
        assert_eq!(line.chars().count(), usize::from(width));
    }
    // The mode stays with bare letters from 52 columns up to 71.
    for width in [52, 71] {
        let line = first(width);
        assert!(line.contains("─ sprint ─── R > P > B > R   D ─"), "{line}");
        assert_eq!(line.chars().count(), usize::from(width));
    }
    // Below that the mode is gone too, down to 43 columns.
    for width in [43, 51] {
        let line = first(width);
        assert!(!line.contains("sprint"), "{line}");
        assert!(
            line.starts_with("─ Stopped ─── R > P > B > R   D ─"),
            "{line}"
        );
        assert_eq!(line.chars().count(), usize::from(width));
    }
    // The line only clips below the minimum.
    assert_eq!(first(30), "─ Stopped ─── R > P > B > R");
}

/// A snapshot profile starts the first row with the profile segment.
#[test]
fn a_snapshot_profile_starts_the_first_row_with_profile() {
    let app = App::new(
        support::snapshot("## Group 1\n- [ ] T1.1: x\n")
            .profile(Some("cheap"))
            .build(),
        "0.1.0".into(),
    );
    let drawn = draw(&app, 80, 14);
    let first_line = drawn.lines().next().unwrap();
    assert!(first_line.starts_with("─ Stopped ─ sprint ─ cheap ───"));
}

/// A 12-character profile name shows as truncated (9 chars + …).
#[test]
fn a_twelve_char_profile_shows_as_truncated() {
    let app = App::new(
        support::snapshot("## Group 1\n- [ ] T1.1: x\n")
            .profile(Some("twelve-chars"))
            .build(),
        "0.1.0".into(),
    );
    let drawn = draw(&app, 80, 14);
    let first_line = drawn.lines().next().unwrap();
    assert!(first_line.contains("twelve-ch…"));
}

/// A ProfilesChanged event with active profile updates the rail.
#[test]
fn profiles_changed_with_active_updates_the_rail() {
    let mut app = app();
    // Initially no profile
    let drawn = draw(&app, 80, 14);
    let first_line = drawn.lines().next().unwrap();
    assert!(!first_line.contains("cheap"));

    // Apply ProfilesChanged with active profile
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["alpha".into(), "cheap".into()],
        active: Some("cheap".into()),
    });
    let drawn = draw(&app, 80, 14);
    let first_line = drawn.lines().next().unwrap();
    assert!(first_line.contains("─ cheap"));
}

/// A ProfilesChanged event with active None removes the profile segment.
#[test]
fn profiles_changed_with_none_removes_the_profile_segment() {
    let mut app = App::new(
        support::snapshot("## Group 1\n- [ ] T1.1: x\n")
            .profile(Some("cheap"))
            .build(),
        "0.1.0".into(),
    );
    // Initially has profile
    let drawn = draw(&app, 80, 14);
    let first_line = drawn.lines().next().unwrap();
    assert!(first_line.contains("─ cheap"));

    // Apply ProfilesChanged with no active profile
    app.apply(EngineEvent::ProfilesChanged {
        profiles: vec!["alpha".into(), "cheap".into()],
        active: None,
    });
    let drawn = draw(&app, 80, 14);
    let first_line = drawn.lines().next().unwrap();
    assert!(!first_line.contains("cheap"));
}

/// A snapshot profile wins over a different one in a replayed recent event.
#[test]
fn a_snapshot_profile_wins_over_replayed_event() {
    let app = App::new(
        Snapshot {
            project_dir: "/home/user/demo".into(),
            phase: Phase::Startup,
            tasks: task::parse("## Group 1\n- [ ] T1.1: x\n"),
            current_task: None,
            planning: false,
            discovering: false,
            provider: String::new(),
            model: String::new(),
            settings: BTreeMap::new(),
            overrides: BTreeMap::new(),
            profiles: vec!["old".into(), "new".into()],
            profile: Some("new".into()),
            pipeline: PipelineState::today(),
            model_catalog: Vec::new(),
            soft_stop_pending: false,
            recent: vec![EngineEvent::ProfilesChanged {
                profiles: vec!["old".into(), "new".into()],
                active: Some("old".into()),
            }],
        },
        "0.1.0".into(),
    );
    // The snapshot profile should win, not the replayed event's old profile
    let drawn = draw(&app, 80, 14);
    let first_line = drawn.lines().next().unwrap();
    assert!(first_line.contains("─ new"));
    assert!(!first_line.contains("─ old"));
}

#[test]
fn output_title_keeps_everything_when_wide_and_drops_parts_when_narrow() {
    let full = " Builder | Claude - claude-sonnet-5.5 ";
    let wide = full.chars().count();
    assert_eq!(
        output_title("Builder", "Claude", "claude-sonnet-5.5", wide),
        full
    );
    assert_eq!(
        output_title("Builder", "Claude", "claude-sonnet-5.5", 100),
        full
    );
    // One column short: the model goes first.
    assert_eq!(
        output_title("Builder", "Claude", "claude-sonnet-5.5", wide - 1),
        " Builder | Claude "
    );
    // Then the provider name.
    assert_eq!(
        output_title(
            "Builder",
            "Claude",
            "claude-sonnet-5.5",
            " Builder | Claude ".chars().count() - 1
        ),
        " Builder "
    );
    // The agent type never goes away.
    assert_eq!(
        output_title("Builder", "Claude", "claude-sonnet-5.5", 0),
        " Builder "
    );
    // Without a known model the provider-only form is the full title.
    assert_eq!(
        output_title("Builder", "Mistral", "", 20),
        " Builder | Mistral "
    );
    assert_eq!(
        output_title(
            "Builder",
            "Mistral",
            "",
            " Builder | Mistral ".chars().count() - 1
        ),
        " Builder "
    );
    // Without a provider there is only the agent type.
    assert_eq!(
        output_title("Builder", "", "claude-sonnet-5.5", 100),
        " Builder "
    );
}

#[test]
fn output_title_parts_drop_the_model_then_the_provider_then_the_timer() {
    let full = " Builder | Claude - claude-sonnet-5.5 ";
    let timer = " 12:34 ";
    // Wide: everything fits, the timer on the right.
    assert_eq!(
        output_title_parts("Builder", "Claude", "claude-sonnet-5.5", Some("12:34"), 100),
        (full.to_string(), timer.to_string())
    );
    // One column short of the full title plus the timer: the model goes first.
    let wide = full.chars().count() + timer.chars().count();
    assert_eq!(
        output_title_parts(
            "Builder",
            "Claude",
            "claude-sonnet-5.5",
            Some("12:34"),
            wide - 1
        ),
        (" Builder | Claude ".to_string(), timer.to_string())
    );
    // Then the provider; the agent type keeps its timer.
    let with_provider = " Builder | Claude ".chars().count();
    assert_eq!(
        output_title_parts(
            "Builder",
            "Claude",
            "claude-sonnet-5.5",
            Some("12:34"),
            with_provider + timer.chars().count() - 1
        ),
        (" Builder ".to_string(), timer.to_string())
    );
    // Just above the agent-plus-timer threshold both stay.
    assert_eq!(
        output_title_parts(
            "Builder",
            "Claude",
            "claude-sonnet-5.5",
            Some("12:34"),
            " Builder ".chars().count() + timer.chars().count()
        ),
        (" Builder ".to_string(), timer.to_string())
    );
    // Below it the timer goes, the agent type stays.
    assert_eq!(
        output_title_parts(
            "Builder",
            "Claude",
            "claude-sonnet-5.5",
            Some("12:34"),
            " Builder ".chars().count() + timer.chars().count() - 1
        ),
        (" Builder ".to_string(), String::new())
    );
    // Very narrow: never an empty left side, no timer.
    assert_eq!(
        output_title_parts("Builder", "Claude", "claude-sonnet-5.5", Some("12:34"), 0),
        (" Builder ".to_string(), String::new())
    );
}

#[test]
fn output_title_parts_without_a_timer_reproduce_the_plain_title() {
    let full = " Builder | Claude - claude-sonnet-5.5 ";
    for (provider, model, width, expected) in [
        ("Claude", "claude-sonnet-5.5", 100, full),
        (
            "Claude",
            "claude-sonnet-5.5",
            full.chars().count() - 1,
            " Builder | Claude ",
        ),
        ("Claude", "claude-sonnet-5.5", 9, " Builder "),
        ("Mistral", "", 20, " Builder | Mistral "),
        ("", "claude-sonnet-5.5", 100, " Builder "),
    ] {
        assert_eq!(
            output_title_parts("Builder", provider, model, None, width),
            (expected.to_string(), String::new())
        );
        assert_eq!(output_title("Builder", provider, model, width), expected);
    }
    // Without a provider the timer still shows next to the agent type.
    assert_eq!(
        output_title_parts("Builder", "", "claude-sonnet-5.5", Some("12:34"), 100),
        (" Builder ".to_string(), " 12:34 ".to_string())
    );
}

/// One title segment of row 1 (the output frame's top border, below the rail): every cell shows
/// `text` in `colour`, bold only when the agent name is under test.
#[test]
fn output_frame_title_colours_only_the_agent_type() {
    use patok_tui::Theme;
    use ratatui::buffer::Buffer;
    use ratatui::style::{Color, Modifier};

    fn assert_segment(buffer: &Buffer, x: u16, text: &str, colour: Color, bold: bool) {
        for (i, ch) in text.chars().enumerate() {
            let cell = &buffer[(x + i as u16, 1)];
            assert_eq!(cell.symbol(), ch.to_string(), "cell ({}, 1)", x + i as u16);
            assert_eq!(
                cell.style().fg,
                Some(colour),
                "cell ({}, 1) colour: {:?}",
                x + i as u16,
                cell.style()
            );
            assert_eq!(
                cell.style().add_modifier.contains(Modifier::BOLD),
                bold,
                "cell ({}, 1) bold: {:?}",
                x + i as u16,
                cell.style()
            );
        }
    }

    let mut app = app();
    app.run.provider = "claude".into();
    app.run.model = "claude-sonnet-5.5".into();
    let t0 = Instant::now();
    app.clock.now.set(t0);
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    // A frozen clock advanced by hand makes the timer deterministic.
    app.clock.now.set(t0 + Duration::from_secs(65));

    let detail = Theme::DARK.muted_text;
    // Builder: the name carries the builder colour and bold; the separator,
    // provider, model and the right-aligned timer are all gray. The run-active
    // rail (T50.1) shifts the frame right, so the title's columns derive from
    // the recorded frame rect.
    let buffer = draw_buffer(&app);
    let x = app.layout.output_area.get().x + 1;
    assert_segment(
        &buffer,
        x,
        " Builder",
        Theme::agent_name_color(Theme::DARK, "builder"),
        true,
    );
    assert_segment(&buffer, x + 8, " | Claude Code", detail, false);
    assert_segment(&buffer, x + 22, " - claude-sonnet-5.5 ", detail, false);
    // The timer stays anchored to the frame's right edge, which the rail does
    // not move.
    let timer = app.layout.output_area.get().right() - 8;
    assert_segment(&buffer, timer, " 01:05 ", detail, false);

    // Planner: only the name's colour changes; the same gray covers the rest.
    app.apply(EngineEvent::AgentChanged {
        agent: "planner".into(),
        started_ms: 0,
    });
    let buffer = draw_buffer(&app);
    let x = app.layout.output_area.get().x + 1;
    assert_segment(
        &buffer,
        x,
        " Planner",
        Theme::agent_name_color(Theme::DARK, "planner"),
        true,
    );
    assert_segment(&buffer, x + 8, " | Claude Code", detail, false);
    assert_segment(&buffer, x + 22, " - claude-sonnet-5.5 ", detail, false);
    // The timer stays anchored to the frame's right edge, which the rail does
    // not move.
    let timer = app.layout.output_area.get().right() - 8;
    assert_segment(&buffer, timer, " 01:05 ", detail, false);
}

#[test]
fn output_title_spans_concatenate_to_the_string_parts_and_split_the_colours() {
    use ratatui::style::{Color, Modifier};
    use ratatui::text::Span;

    let agent_colour = Color::Green;
    let detail_colour = Color::DarkGray;
    for (provider, model) in [
        ("Claude", "claude-sonnet-5.5"),
        ("Mistral", ""),
        ("", "claude-sonnet-5.5"),
    ] {
        for timer in [None, Some("12:34")] {
            for width in 0..=60 {
                let (left_spans, right_spans) = output_title_spans(
                    "Builder",
                    provider,
                    model,
                    timer,
                    width,
                    agent_colour,
                    detail_colour,
                );
                let (left, right) = output_title_parts("Builder", provider, model, timer, width);
                let text = |spans: &[Span<'_>]| {
                    spans
                        .iter()
                        .map(|span| span.content.clone().into_owned())
                        .collect::<String>()
                };
                assert_eq!(
                    text(&left_spans),
                    left,
                    "{provider}/{model}/timer {timer:?}/width {width}"
                );
                assert_eq!(
                    text(&right_spans),
                    right,
                    "{provider}/{model}/timer {timer:?}/width {width}"
                );
                // The first span is the agent type name: agent colour and bold.
                let first = &left_spans[0];
                assert_eq!(first.style.fg, Some(agent_colour));
                assert!(first.style.add_modifier.contains(Modifier::BOLD));
                // Every other span is low-emphasis detail: gray, no bold.
                for span in left_spans.iter().skip(1).chain(right_spans.iter()) {
                    assert_eq!(span.style.fg, Some(detail_colour));
                    assert!(!span.style.add_modifier.contains(Modifier::BOLD));
                }
            }
        }
    }
}

#[test]
fn format_elapsed_pads_minutes_and_seconds() {
    assert_eq!(format_elapsed(Duration::from_secs(0)), "00:00");
    assert_eq!(format_elapsed(Duration::from_secs(9)), "00:09");
    assert_eq!(format_elapsed(Duration::from_secs(65)), "01:05");
    assert_eq!(format_elapsed(Duration::from_secs(75 * 60 + 30)), "75:30");
    assert_eq!(format_elapsed(Duration::from_secs(3600)), "60:00");
}

#[test]
fn the_timer_renders_right_aligned_on_the_title_line_while_a_session_runs() {
    let mut app = app();
    let t0 = Instant::now();
    app.clock.now.set(t0);
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    // A frozen clock advanced by hand makes the timer deterministic.
    app.clock.now.set(t0 + Duration::from_secs(65));
    let screen = draw(&app, 80, 14);
    // The rail takes the first row; the output frame's title is the second.
    let title = screen.lines().nth(1).unwrap();
    assert!(title.contains("┌ Builder"), "{title}");
    assert!(
        title.ends_with(" 01:05 ┐"),
        "the timer is right-aligned: {title}"
    );
    // Narrowing drops the model first, then the provider; the timer survives both.
    app.run.provider = "claude".into();
    app.run.model = "claude-sonnet-5.5".into();
    let title = draw(&app, 40, 12).lines().nth(1).unwrap().to_string();
    assert!(title.contains(" Builder | Claude Code "), "{title}");
    assert!(title.ends_with(" 01:05 ┐"), "{title}");
    let title = draw(&app, 26, 10).lines().nth(1).unwrap().to_string();
    assert!(title.contains("┌ Builder "), "{title}");
    assert!(title.ends_with(" 01:05 ┐"), "{title}");
    // Very narrow: the timer is the last element to disappear.
    let title = draw(&app, 17, 10).lines().nth(1).unwrap().to_string();
    assert!(title.contains("┌ Builder"), "{title}");
    assert!(!title.contains("01:05"), "{title}");
}

#[test]
fn the_timer_hides_while_idle_and_returns_for_the_next_session() {
    // Idle: no timer on the rail or on the title line (the idle output frame
    // is collapsed to its one line at this height).
    let mut app = app();
    let screen = draw(&app, 80, 14);
    let rail = screen.lines().next().unwrap();
    let title = screen.lines().nth(1).unwrap().to_string();
    assert!(title.starts_with("─ Builder"), "{title}");
    assert!(!title.contains("00:00"), "{title}");
    assert!(!rail.contains("00:00"), "{rail}");

    // A session starts and the timer appears.
    let t0 = Instant::now();
    app.clock.now.set(t0);
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    let screen = draw(&app, 80, 14);
    let title = screen.lines().nth(1).unwrap().to_string();
    assert!(title.ends_with(" 00:00 ┐"), "{title}");
    // The rail's timer is the same session clock.
    let rail = screen.lines().next().unwrap();
    assert!(rail.ends_with(" 00:00 ─"), "{rail}");

    // The session ends: the timer hides again, the left side stays.
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Startup,
    });
    assert_eq!(app.session_elapsed(), None);
    let screen = draw(&app, 80, 14);
    let title = screen.lines().nth(1).unwrap().to_string();
    assert!(title.starts_with("─ Builder"), "{title}");
    assert!(!title.contains("00:00"), "{title}");
    assert!(!screen.lines().next().unwrap().contains("00:00"));

    // The next session restarts it from zero.
    app.clock.now.set(t0 + Duration::from_secs(3 * 60 + 7));
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    assert_eq!(app.session_elapsed(), Some(Duration::from_secs(0)));
    let title = draw(&app, 80, 14).lines().nth(1).unwrap().to_string();
    assert!(title.ends_with(" 00:00 ┐"), "{title}");
    app.clock
        .now
        .set(app.clock.now.get() + Duration::from_secs(3 * 60 + 7));
    assert_eq!(app.session_elapsed(), Some(Duration::from_secs(3 * 60 + 7)));
    let title = draw(&app, 80, 14).lines().nth(1).unwrap().to_string();
    assert!(title.ends_with(" 03:07 ┐"), "{title}");
}

#[test]
fn output_frame_title_truncates_when_the_pane_is_narrow() {
    let mut app = app();
    app.run.provider = "claude".into();
    app.run.model = "claude-sonnet-5.5".into();
    // 40 columns leave the output frame too narrow for the model.
    insta::assert_snapshot!(draw(&app, 40, 12));
    // Narrower still: the provider goes too, leaving the agent type.
    app.run.provider = "claude".into();
    app.run.model = String::new();
    insta::assert_snapshot!(draw(&app, 26, 10));
}

/// One completed agent session as the shell sees it: a build that ran, streamed
/// one line and ended, leaving the finished line as the pane's last status line.
fn finished_run(agent_name: &str, outcome: SessionOutcome, duration_ms: u64) -> App {
    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(EngineEvent::AgentChanged {
        agent: agent_name.into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Text {
        text: "working on it".into(),
    }));
    app.apply(EngineEvent::AgentFinished {
        agent: agent_name.into(),
        outcome,
        duration_ms,
        slot: None,
    });
    app.apply(EngineEvent::TaskFinished {
        id: "T1.2".into(),
        outcome: TaskOutcome::Done,
        commit: Some("abc1234".into()),
    });
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Startup,
    });
    app
}

#[test]
fn a_started_builder_session_leaves_the_starting_line_before_the_finished_line() {
    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(EngineEvent::AgentStarted {
        agent: "builder".into(),
        provider: "mock".into(),
        model: None,
        prompt: String::new(),
        slot: None,
    });
    app.apply(EngineEvent::AgentChanged {
        agent: "builder".into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Text {
        text: "working on it".into(),
    }));
    app.apply(EngineEvent::AgentFinished {
        agent: "builder".into(),
        outcome: SessionOutcome::Finished,
        duration_ms: 125_000,
        slot: None,
    });
    // The starting line pairs with the finished line: the pane shows it first
    // (T78.1), exactly once, with no model because none is configured.
    let lines: Vec<&str> = app
        .run
        .output
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    let started_at = lines
        .iter()
        .position(|line| *line == "Builder started (mock)")
        .expect("the starting line is in the pane");
    let finished_at = lines
        .iter()
        .position(|line| *line == "Builder finished in 2 min 05 sec")
        .expect("the finished line is in the pane");
    assert!(started_at < finished_at, "lines: {lines:?}");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("started ("))
            .count(),
        1,
        "lines: {lines:?}"
    );
    // Both lines of the pair are visible at once on a tall terminal, in order.
    let screen = draw(&app, 80, 24);
    assert!(screen.contains("Builder started (mock)"), "{screen}");
    assert!(
        screen.contains("Builder finished in 2 min 05 sec"),
        "{screen}"
    );
    assert!(
        screen.find("Builder started (mock)").unwrap()
            < screen.find("Builder finished in 2 min 05 sec").unwrap(),
        "{screen}"
    );
    insta::assert_snapshot!(screen);
}

#[test]
fn a_started_line_with_a_model_shows_it() {
    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::AgentStarted {
        agent: "builder".into(),
        provider: "mock".into(),
        model: Some("m-brand".into()),
        prompt: String::new(),
        slot: None,
    });
    let screen = draw(&app, 80, 14);
    assert!(
        screen.contains("Builder started (mock, m-brand)"),
        "{screen}"
    );
    insta::assert_snapshot!(screen);
}

#[test]
fn a_finished_builder_session_leaves_one_status_line_and_hides_the_timer() {
    let app = finished_run("builder", SessionOutcome::Finished, 125_000);
    // The session is over: the title timer hides as before (T31.1).
    assert_eq!(app.session_elapsed(), None);
    let screen = draw(&app, 80, 24);
    assert!(
        screen.contains("Builder finished in 2 min 05 sec"),
        "{screen}"
    );
    assert!(!screen.contains("00:00"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn a_finished_plan_stage_planner_line_precedes_the_builder_announcement() {
    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(EngineEvent::AgentChanged {
        agent: "planner".into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Text {
        text: "drafting the plan".into(),
    }));
    app.apply(EngineEvent::AgentFinished {
        agent: "planner".into(),
        outcome: SessionOutcome::Finished,
        duration_ms: 45_000,
        slot: None,
    });
    let planner_screen = draw(&app, 80, 14);
    assert!(
        planner_screen.contains("Planner finished in 45 sec"),
        "{planner_screen}"
    );
    insta::assert_snapshot!(planner_screen);

    // The builder takes over: the finished line stays above the builder's output.
    app.apply(EngineEvent::AgentChanged {
        agent: "builder".into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Text {
        text: "carrying out the plan".into(),
    }));
    let builder_screen = draw(&app, 80, 14);
    assert!(builder_screen.contains("Builder"), "{builder_screen}");
    assert!(
        builder_screen.contains("Planner finished in 45 sec"),
        "{builder_screen}"
    );
    insta::assert_snapshot!(builder_screen);
}

#[test]
fn a_sub_minute_run_formats_seconds_alone() {
    let app = finished_run("builder", SessionOutcome::Finished, 12_000);
    let screen = draw(&app, 80, 24);
    assert!(screen.contains("Builder finished in 12 sec"), "{screen}");
}

#[test]
fn an_over_an_hour_run_formats_hours_and_minutes() {
    let app = finished_run("builder", SessionOutcome::Finished, 3_900_000);
    let screen = draw(&app, 80, 24);
    assert!(
        screen.contains("Builder finished in 1 h 05 min"),
        "{screen}"
    );
}

#[test]
fn a_failed_session_still_shows_its_duration() {
    let app = finished_run("builder", SessionOutcome::Failed, 125_000);
    let screen = draw(&app, 80, 24);
    assert!(
        screen.contains("Builder failed in 2 min 05 sec"),
        "{screen}"
    );
}

#[test]
fn a_discovery_run_leaves_its_own_finished_line() {
    let mut app = app();
    app.apply(EngineEvent::DiscoveryChanged { discovering: true });
    app.apply(EngineEvent::AgentChanged {
        agent: "discovery".into(),
        started_ms: 0,
    });
    app.apply(agent(AgentEvent::Text {
        text: "scanning the project".into(),
    }));
    app.apply(EngineEvent::AgentFinished {
        agent: "discovery".into(),
        outcome: SessionOutcome::Finished,
        duration_ms: 45_000,
        slot: None,
    });
    app.apply(EngineEvent::DiscoveryChanged { discovering: false });
    let screen = draw(&app, 80, 24);
    assert!(screen.contains("Discovery finished in 45 sec"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn the_lifecycle_status_lines_carry_the_status_colour_in_full() {
    use patok_config::{THEME_KEYS, Theme as ThemeKey};
    use patok_tui::Theme;
    use ratatui::style::Color;

    fn cell_of(buffer: &ratatui::buffer::Buffer, text: &str) -> (u16, u16) {
        (0..24)
            .find_map(|y| {
                let row: String = (0..80).map(|x| buffer[(x, y)].symbol()).collect();
                // A byte index would run past the line on rows that carry
                // multibyte symbols (the frame border), so the match's column
                // is the character count before it.
                row.find(text)
                    .map(|at| (y, row[..at].chars().count() as u16))
            })
            .unwrap_or_else(|| panic!("the line {text:?} is on screen"))
    }

    /// Asserts every cell of the line spelling `text` carries the theme's
    /// pane-status colour, the agent's name inside it included (T117.1).
    fn assert_whole_line(buffer: &ratatui::buffer::Buffer, theme: Theme, text: &str, key: &str) {
        let status = theme.agent_text.pane_status;
        let (row, x) = cell_of(buffer, text);
        for (i, _) in text.chars().enumerate() {
            assert_eq!(
                buffer[(x + i as u16, row)].style().fg,
                Some(status),
                "cell ({}, {}) of {text:?} on {key:?}",
                x + i as u16,
                row
            );
        }
    }

    // The whole lifecycle line wears the status colour on every built-in
    // theme; the fixated agent-name colour reaches only the frame title.
    for name in THEME_KEYS {
        let key = ThemeKey::parse(name).expect("THEME_KEYS holds valid names");
        let theme = Theme::resolve(key, Some(true));
        // The lifecycle status colour matches the task/heading colour (T96.1).
        let status = theme.agent_text.pane_status;
        assert_ne!(status, Color::Reset);
        assert_eq!(status, theme.agent_text.heading);

        let mut finished_app = finished_run("builder", SessionOutcome::Finished, 125_000);
        finished_app.tui.theme = key;
        finished_app.tui.truecolor = Some(true);
        let buffer = draw_buffer(&finished_app);
        assert_whole_line(&buffer, theme, "Builder finished in 2 min 05 sec", name);

        let mut app = app();
        app.tui.theme = key;
        app.tui.truecolor = Some(true);
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app.apply(EngineEvent::TaskStarted {
            id: "T1.2".into(),
            description: "add the parser for task files".into(),
        });
        app.apply(EngineEvent::AgentStarted {
            agent: "builder".into(),
            provider: "mock".into(),
            model: Some("m-brand".into()),
            prompt: String::new(),
            slot: None,
        });
        app.apply(EngineEvent::AgentChanged {
            agent: "builder".into(),
            started_ms: 0,
        });
        let buffer = draw_buffer(&app);
        assert_whole_line(&buffer, theme, "Builder started (mock, m-brand)", name);
    }
}

#[test]
fn a_reattaching_shell_shows_the_finished_line_from_the_replayed_events() {
    let snapshot = snapshot(TASKS)
        .project_dir("/p")
        .recent(vec![
            EngineEvent::PhaseChanged {
                phase: Phase::Running,
            },
            EngineEvent::TaskStarted {
                id: "T1.2".into(),
                description: "add the parser for task files".into(),
            },
            EngineEvent::AgentChanged {
                agent: "builder".into(),
                started_ms: 0,
            },
            agent(AgentEvent::Text {
                text: "replayed line".into(),
            }),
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
            EngineEvent::PhaseChanged {
                phase: Phase::Startup,
            },
        ])
        .build();
    let app = App::new(snapshot, "0.1.0".into());
    assert!(app.is_idle());
    assert_eq!(app.session_elapsed(), None);
    let screen = draw(&app, 80, 24);
    assert!(
        screen.contains("Builder finished in 2 min 05 sec"),
        "{screen}"
    );
}

#[test]
fn a_reattaching_shell_shows_the_starting_line_from_the_replayed_events() {
    let snapshot = snapshot(TASKS)
        .project_dir("/p")
        .recent(vec![
            EngineEvent::PhaseChanged {
                phase: Phase::Running,
            },
            EngineEvent::TaskStarted {
                id: "T1.2".into(),
                description: "add the parser for task files".into(),
            },
            EngineEvent::AgentStarted {
                agent: "builder".into(),
                provider: "mock".into(),
                model: Some("m-brand".into()),
                prompt: String::new(),
                slot: None,
            },
            EngineEvent::AgentChanged {
                agent: "builder".into(),
                started_ms: 0,
            },
            agent(AgentEvent::Text {
                text: "replayed line".into(),
            }),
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
            EngineEvent::PhaseChanged {
                phase: Phase::Startup,
            },
        ])
        .build();
    let app = App::new(snapshot, "0.1.0".into());
    assert!(app.is_idle());
    // The replayed starting line pairs with the finished line, in order (T78.1).
    let lines: Vec<&str> = app
        .run
        .output
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    let started_at = lines
        .iter()
        .position(|line| *line == "Builder started (mock, m-brand)")
        .expect("the starting line is replayed into the pane");
    let finished_at = lines
        .iter()
        .position(|line| *line == "Builder finished in 2 min 05 sec")
        .expect("the finished line is replayed into the pane");
    assert!(started_at < finished_at, "lines: {lines:?}");
    let screen = draw(&app, 80, 24);
    assert!(
        screen.contains("Builder started (mock, m-brand)"),
        "{screen}"
    );
    assert!(
        screen.contains("Builder finished in 2 min 05 sec"),
        "{screen}"
    );
    assert!(
        screen.find("Builder started (mock, m-brand)").unwrap()
            < screen.find("Builder finished in 2 min 05 sec").unwrap(),
        "{screen}"
    );
}

#[test]
fn an_agent_changed_with_started_ms_reanchors_the_running_timer() {
    let mut app = app();
    let t0 = Instant::now();
    app.clock.now.set(t0);
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    // The busy transition anchors at arrival until an announcement replaces it.
    app.clock.now.set(t0 + Duration::from_secs(10));
    assert_eq!(app.session_elapsed(), Some(Duration::from_secs(10)));

    // The engine-recorded start (65 seconds ago) re-anchors the timer, so it
    // and the finished line derive from the same session timing (T42.1).
    let epoch_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    app.apply(EngineEvent::AgentChanged {
        agent: "builder".into(),
        started_ms: epoch_ms - 65_000,
    });
    let start = app.clock.session_start.expect("the timer is anchored");
    let elapsed = Instant::now().duration_since(start).as_secs();
    assert!(
        (60..=70).contains(&elapsed),
        "anchored {elapsed} seconds back"
    );
    app.clock.now.set(start + Duration::from_secs(65));
    assert_eq!(app.session_elapsed(), Some(Duration::from_secs(65)));

    // A legacy announcement without a start time leaves the anchor alone.
    let before = app.clock.session_start;
    app.apply(EngineEvent::AgentChanged {
        agent: "builder".into(),
        started_ms: 0,
    });
    assert_eq!(app.clock.session_start, before);
}

#[test]
fn reattach_replays_recent_output_without_counting_it() {
    let snapshot = snapshot(TASKS)
        .project_dir("/p")
        .phase(Phase::Running)
        .current_task("T1.2")
        .recent(vec![
            EngineEvent::TaskFinished {
                id: "T1.1".into(),
                outcome: TaskOutcome::Done,
                commit: None,
            },
            EngineEvent::TaskStarted {
                id: "T1.2".into(),
                description: "add the parser for task files".into(),
            },
            agent(AgentEvent::Text {
                text: "replayed line".into(),
            }),
        ])
        .build();
    let app = App::new(snapshot, "0.1.0".into());
    assert_eq!(app.run.completed, 0);
    assert!(draw(&app, 80, 13).contains("replayed line"));
}

#[test]
fn keys_map_to_actions() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_tui::Action;
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);

    let mut app = app();
    // Enter starts the build loop while pending tasks remain (T46.1).
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Action::StartBuild
    );
    // The old `s` key no longer triggers anything.
    assert_eq!(app.on_key(key('s')), Action::None);
    assert!(!app.stop_open());
    assert_eq!(app.status, None);
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    // While running, Esc opens the stop dialog instead (T46.1).
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Action::None
    );
    assert!(app.stop_open());
    assert_eq!(app.status, None);
    // A second Esc closes it; the build continues.
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Action::None
    );
    assert!(!app.stop_open());
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Action::Detach
    );
    assert_eq!(app.on_key(key('q')), Action::Quit);
    assert!(app.run.stopping);
    // A pending soft stop keeps the navigation keys working (D23.1); the
    // second q turns it into a NOW interrupt, after which only detach, q
    // and Esc act.
    assert_eq!(app.on_key(key('q')), Action::Interrupt);
    assert_eq!(app.on_key(key('s')), Action::None);
    assert_eq!(app.on_key(key('d')), Action::Detach);
}

/// The `s` key is gone (T46.1): it triggers no action, no hint and no status
/// message in any engine state.
#[test]
fn the_s_key_triggers_nothing_in_any_state() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_tui::Action;
    let s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);

    // Idle: no build start, no message.
    let mut idle = app();
    assert_eq!(idle.on_key(s), Action::None);
    assert_eq!(idle.status, None);
    assert!(!idle.stop_open());
    assert!(!idle.run.stopping);

    // While a build runs: no stop dialog, no message.
    let mut running = app();
    running.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    assert_eq!(running.on_key(s), Action::None);
    assert!(!running.stop_open());
    assert_eq!(running.status, None);

    // During a planner run: no refusal, no message.
    let mut planning = app();
    planning.apply(EngineEvent::AgentChanged {
        agent: "planner".into(),
        started_ms: 0,
    });
    planning.apply(EngineEvent::PlanningChanged { planning: true });
    assert_eq!(planning.on_key(s), Action::None);
    assert_eq!(planning.status, None);

    // During a discovery round: no refusal, no message.
    let mut discovering = app();
    discovering.apply(EngineEvent::DiscoveryChanged { discovering: true });
    assert_eq!(discovering.on_key(s), Action::None);
    assert_eq!(discovering.status, None);

    // While a soft stop is pending: no escalation to the interrupt.
    let mut stopping = app();
    stopping.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    assert_eq!(
        stopping.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Action::Quit
    );
    assert_eq!(stopping.on_key(s), Action::None);
    assert!(stopping.run.stopping, "the pending soft stop is untouched");
    assert!(!stopping.stop_open());
}

/// The m menu opens with `m` from every engine state, so the status bar
/// advertises it beside the idle Enter hint in all of them (T128.1); the
/// settings, theme, detach and quit chips it replaced are gone.
#[test]
fn the_status_bar_advertises_the_menu_key_in_every_engine_state() {
    use ratatui::style::Modifier;

    // A wide terminal fits the merged status line whole (T86.1): the chips on
    // the left, the hint strip right-aligned behind them, so the exact line
    // pins the menu chip's place and the order of the remaining hint.
    let strip = |app: &App| draw(app, 130, 14).lines().last().unwrap().to_string();
    let merged = |chips: &str, hints: &str| {
        let pad = 130 - chips.chars().count() - hints.chars().count() - 1;
        format!("{chips}{}{hints}", " ".repeat(pad))
    };

    let idle = app();
    assert_eq!(strip(&idle), merged("", " [ Enter ] start  [ m ] menu"));

    let mut running = app();
    running.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    assert_eq!(strip(&running), merged("", " [ Esc ] stop  [ m ] menu"));

    let mut planning = app();
    planning.apply(EngineEvent::AgentChanged {
        agent: "planner".into(),
        started_ms: 0,
    });
    planning.apply(EngineEvent::PlanningChanged { planning: true });
    assert_eq!(planning.status, None);
    assert_eq!(strip(&planning), merged("", " [ Esc ] stop  [ m ] menu"));

    let mut discovering = app();
    discovering.apply(EngineEvent::DiscoveryChanged { discovering: true });
    assert_eq!(strip(&discovering), merged("", " [ Esc ] stop  [ m ] menu"));

    // The add-tasks, Tab and scroll chips are gone from the status line
    // (T73.1), and so are the secondary chips the m menu replaced: their keys
    // still work through the menu's entries.
    for app in [&idle, &running, &planning, &discovering] {
        let strip = strip(app);
        assert!(!strip.contains(" a add "), "{strip}");
        assert!(!strip.contains(" scroll "), "{strip}");
        assert!(!strip.contains(" Tab "), "{strip}");
        assert!(!strip.contains(" settings "), "{strip}");
        assert!(!strip.contains(" theme "), "{strip}");
        assert!(!strip.contains(" detach "), "{strip}");
        assert!(!strip.contains(" quit "), "{strip}");
        assert!(!strip.contains(" stop build "), "{strip}");
    }

    // The shorter strip now fits an 80-column line whole, through the
    // menu chip; no `s` chip survives anywhere.
    let narrow = draw(&idle, 80, 14).lines().last().unwrap().to_string();
    assert!(narrow.contains(" menu"), "{narrow}");
    assert!(narrow.ends_with("[ m ] menu"), "{narrow}");
    assert!(!narrow.contains(" s "), "{narrow}");

    // The interactive chips (T133.1, T134.1, T141.1) render through the
    // shared modal button formatting: the brackets and the key of each
    // button wear the modal buttons' accent so they recolour with the active
    // theme, while each label wears the buttons' regular foreground.
    let theme = patok_tui::Theme::DARK;
    let mut terminal = Terminal::new(TestBackend::new(130, 14)).unwrap();
    terminal.draw(|frame| render(frame, &idle)).unwrap();
    let buffer = terminal.backend().buffer();
    let row: u16 = 13;
    // One symbol per column, so chip positions stay column indices -- the
    // strip's arrows are multi-byte, which would skew a plain `str::find`.
    let symbols: Vec<&str> = (0..130u16).map(|x| buffer[(x, row)].symbol()).collect();
    let column = |chip: &[&str]| {
        (0..=130 - chip.len())
            .find(|&x| (0..chip.len()).all(|i| symbols[x + i] == chip[i]))
            .unwrap_or_else(|| panic!("{chip:?} is not on the strip"))
    };
    let enter = column(&[" ", "[", " ", "E", "n", "t", "e", "r", " ", "]", " "]);
    let menu_key = column(&[" ", "[", " ", "m", " ", "]", " "]);
    for (name, x, width) in [("Enter", enter as u16, 11u16), ("m", menu_key as u16, 7)] {
        for offset in 0..width {
            let style = buffer[(x + offset, row)].style();
            assert_eq!(style.fg, Some(theme.highlighted_text), "the {name} accent");
            assert_eq!(style.bg, Some(theme.background), "the {name} background");
            assert!(
                !style.add_modifier.contains(Modifier::BOLD),
                "the {name} key stays unbold"
            );
        }
    }
    for (name, x, width) in [
        ("start label", enter as u16 + 11, 6u16),
        ("menu label", menu_key as u16 + 7, 5),
    ] {
        for offset in 0..width {
            assert_eq!(
                buffer[(x + offset, row)].style().fg,
                Some(theme.normal_text),
                "the {name} colour"
            );
        }
    }
    // The menu label is the strip's last content.
    assert_eq!(symbols[menu_key + 7..menu_key + 12].concat(), "menu ");
}

/// The status bar's interactive chips are modal buttons (T133.1, T134.1,
/// T141.1): in both the default and a palette theme the idle Enter chip and
/// the running Esc stop chip join the m menu chip in rendering through the
/// shared button formatting -- the brackets and the key in the button
/// accent, the label after them in the buttons' regular foreground, no chip
/// background, no bold. No other status-bar cell does.
#[test]
fn only_the_interactive_chips_wear_the_button_accent() {
    use patok_config::Theme as ThemeKey;
    use ratatui::style::Modifier;

    for theme_key in [ThemeKey::Dark, ThemeKey::TokyoNightDark] {
        let theme = patok_tui::Theme::resolve(theme_key, Some(true));
        let mut terminal = Terminal::new(TestBackend::new(130, 14)).unwrap();
        let row: u16 = 13;

        // The idle strip: the Enter and m buttons are the buttons.
        let mut idle = app();
        idle.tui.theme = theme_key;
        idle.tui.truecolor = Some(true);
        terminal.draw(|frame| render(frame, &idle)).unwrap();
        let buffer = terminal.backend().buffer();
        // One symbol per column, so chip positions stay column indices.
        let symbols: Vec<&str> = (0..130u16).map(|x| buffer[(x, row)].symbol()).collect();
        let column = |chip: &[&str]| {
            (0..=130 - chip.len())
                .find(|&x| (0..chip.len()).all(|i| symbols[x + i] == chip[i]))
                .unwrap_or_else(|| panic!("{chip:?} is not on the strip"))
        };
        let enter = column(&[" ", "[", " ", "E", "n", "t", "e", "r", " ", "]", " "]);
        let menu_key = column(&[" ", "[", " ", "m", " ", "]", " "]);
        // Each button's own width: 11 key-span columns in the accent, the
        // label columns in the regular foreground.
        for (name, x, key_width, width) in [
            ("Enter button", enter as u16, 11u16, 17u16),
            ("m button", menu_key as u16, 7, 12),
        ] {
            for offset in 0..width {
                let style = buffer[(x + offset, row)].style();
                let expected = if offset < key_width {
                    theme.highlighted_text
                } else {
                    theme.normal_text
                };
                assert_eq!(style.fg, Some(expected), "{name} cell {offset}");
                assert_eq!(style.bg, Some(theme.background), "{name} background");
                assert!(!style.add_modifier.contains(Modifier::BOLD), "{name} bold");
            }
        }
        assert_eq!(symbols[menu_key + 7..menu_key + 12].concat(), "menu ");
        // No status-bar cell outside the two buttons carries the button
        // accent.
        for x in 0..130u16 {
            if (enter as u16..enter as u16 + 17).contains(&x)
                || (menu_key as u16..menu_key as u16 + 12).contains(&x)
            {
                continue;
            }
            assert_ne!(
                buffer[(x, row)].style().fg,
                Some(theme.highlighted_text),
                "no status-bar cell but the Enter and m buttons wears the button accent at x={x}"
            );
        }

        // The running strip: the Esc stop button joins the buttons the same
        // way.
        let mut running = app();
        running.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        running.tui.theme = theme_key;
        running.tui.truecolor = Some(true);
        terminal.draw(|frame| render(frame, &running)).unwrap();
        let buffer = terminal.backend().buffer();
        let symbols: Vec<&str> = (0..130u16).map(|x| buffer[(x, row)].symbol()).collect();
        let column = |chip: &[&str]| {
            (0..=130 - chip.len())
                .find(|&x| (0..chip.len()).all(|i| symbols[x + i] == chip[i]))
                .unwrap_or_else(|| panic!("{chip:?} is not on the strip"))
        };
        let esc = column(&[" ", "[", " ", "E", "s", "c", " ", "]", " "]);
        let menu_key = column(&[" ", "[", " ", "m", " ", "]", " "]);
        for (name, x, key_width, width) in [
            ("Esc button", esc as u16, 9u16, 14u16),
            ("m button", menu_key as u16, 7, 12),
        ] {
            for offset in 0..width {
                let style = buffer[(x + offset, row)].style();
                let expected = if offset < key_width {
                    theme.highlighted_text
                } else {
                    theme.normal_text
                };
                assert_eq!(style.fg, Some(expected), "{name} cell {offset}");
            }
        }
        for x in 0..130u16 {
            if (esc as u16..esc as u16 + 14).contains(&x)
                || (menu_key as u16..menu_key as u16 + 12).contains(&x)
            {
                continue;
            }
            assert_ne!(
                buffer[(x, row)].style().fg,
                Some(theme.highlighted_text),
                "no running status-bar cell but the Esc and m buttons wears the button accent at x={x}"
            );
        }
    }
}

#[test]
fn second_q_interrupts_the_soft_stop() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_tui::Action;
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);

    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });

    assert_eq!(app.on_key(key('q')), Action::Quit);
    assert!(app.run.stopping);
    // T20.6: the message says only what is happening; the keys that act on
    // the pending stop are button-bar buttons, not instructions in the text.
    assert_eq!(app.run.stop_buttons, Some(patok_tui::StopButtons::SoftStop));
    let status = app.status.as_deref().unwrap();
    assert!(status.contains("stops after the current task"));
    assert!(status.contains("the app keeps running"));

    assert_eq!(app.on_key(key('q')), Action::Interrupt);
    assert_eq!(app.run.stop_buttons, None);
    // Every other key stays swallowed while stopping.
    assert_eq!(app.on_key(key('a')), Action::None);
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Action::None
    );
    assert_eq!(app.on_key(key('d')), Action::Detach);
}

#[test]
fn esc_cancels_a_pending_soft_stop() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_proto::{ShutdownUpdate, shutdown_request, shutdown_update};
    use patok_tui::Action;
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);

    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });

    assert_eq!(app.on_key(key('q')), Action::Quit);
    assert!(app.run.stopping);
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Action::CancelSoftStop
    );
    assert!(!app.run.stopping);
    let status = app.status.as_deref().unwrap();
    assert!(status.contains("Soft stop cancelled"), "status: {status}");

    // The pending SOFT shutdown stream ends with the cancelled update, and the
    // session finishes: the shell is back to normal operation.
    let update = ShutdownUpdate {
        phase: shutdown_update::Phase::Complete as i32,
        message: "Soft stop cancelled -- the build keeps running.".into(),
    };
    patok_tui::shutdown_progress(&mut app, shutdown_request::Scope::Soft, &update);
    assert!(!app.run.stopping);
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Startup,
    });

    // The keys behave normally again: Enter starts the build (pending tasks
    // remain), `s` does nothing, a opens the dialog.
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Action::StartBuild
    );
    assert_eq!(app.on_key(key('s')), Action::None);
    assert_eq!(app.on_key(key('a')), Action::None);
    assert!(app.dialog_open());
}

#[test]
fn s_during_a_pending_soft_stop_does_nothing() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_tui::Action;
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);

    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });

    assert_eq!(app.on_key(key('q')), Action::Quit);
    assert!(app.run.stopping);
    // The old `s` escalation is gone (T46.1): the second q is the only way
    // to interrupt now, so `s` leaves the pending stop untouched.
    assert_eq!(app.on_key(key('s')), Action::None);
    assert!(!app.stop_open(), "the stop dialog must not open");
    assert!(app.run.stopping);
}

/// D22.1: a shell that attaches while a soft stop is pending shows the same
/// pending message and soft-stop buttons as the shell that requested it.
#[test]
fn an_attach_during_a_pending_soft_stop_shows_the_pending_state() {
    use patok_tui::{SOFT_STOP_PENDING, StopButtons};

    let app = App::new(
        snapshot(TASKS)
            .phase(Phase::Running)
            .soft_stop_pending()
            .build(),
        "0.1.0".into(),
    );
    assert!(app.run.stopping);
    assert!(app.run.soft_stop_pending);
    assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    assert_eq!(app.status.as_deref(), Some(SOFT_STOP_PENDING));

    // The snapshot's stop state wins over the replayed events: a replayed
    // planner run that ended cleared the status during the replay, and the
    // pending stop puts its message back.
    let app = App::new(
        snapshot(TASKS)
            .phase(Phase::Running)
            .soft_stop_pending()
            .recent(vec![
                EngineEvent::PlanningChanged { planning: true },
                EngineEvent::PlanningChanged { planning: false },
            ])
            .build(),
        "0.1.0".into(),
    );
    assert!(app.run.stopping);
    assert!(app.run.soft_stop_pending);
    assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    assert_eq!(app.status.as_deref(), Some(SOFT_STOP_PENDING));

    // The converse: a snapshot without a pending stop wins over a replayed
    // start event -- the stop already ended before the attach.
    let app = App::new(
        snapshot(TASKS)
            .phase(Phase::Running)
            .recent(vec![EngineEvent::SoftStopChanged { pending: true }])
            .build(),
        "0.1.0".into(),
    );
    assert!(!app.run.stopping);
    assert!(!app.run.soft_stop_pending);
    assert_eq!(app.run.stop_buttons, None);
    assert_eq!(app.status, None);
}

/// D22.1: on a shell that attached during a pending soft stop, `q`
/// interrupts (it does not request the soft stop again) and Esc cancels the
/// stop instead of opening the stop dialog.
#[test]
fn an_attached_shells_keys_act_on_the_pending_soft_stop() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_tui::Action;
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);

    let mut app = App::new(
        snapshot(TASKS)
            .phase(Phase::Running)
            .soft_stop_pending()
            .build(),
        "0.1.0".into(),
    );

    // q interrupts the pending stop; it does not request a soft stop again.
    assert_eq!(app.on_key(key('q')), Action::Interrupt);

    // Esc cancels the stop: no stop dialog, and the cancelled status stays.
    let mut app = App::new(
        snapshot(TASKS)
            .phase(Phase::Running)
            .soft_stop_pending()
            .build(),
        "0.1.0".into(),
    );
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        Action::CancelSoftStop
    );
    assert!(!app.stop_open(), "the stop dialog must not open");
    assert!(!app.run.stopping);
    let status = app.status.as_deref().unwrap();
    assert!(status.contains("Soft stop cancelled"), "status: {status}");
}

/// D22.1: a `SoftStopChanged` event shows the pending state on a running
/// shell and clears it when the stop ends -- even without this shell's own
/// shutdown stream.
#[test]
fn a_soft_stop_changed_event_shows_and_clears_the_pending_state() {
    use patok_tui::{SOFT_STOP_PENDING, StopButtons};

    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });

    // The stop starts on the engine (another shell requested it): the
    // pending message and buttons show.
    app.apply(EngineEvent::SoftStopChanged { pending: true });
    assert!(app.run.stopping);
    assert!(app.run.soft_stop_pending);
    assert_eq!(app.run.stop_buttons, Some(StopButtons::SoftStop));
    assert_eq!(app.status.as_deref(), Some(SOFT_STOP_PENDING));

    // The stop ends -- cancelled or completed -- and this shell holds no
    // shutdown stream of its own, so the event clears everything.
    app.apply(EngineEvent::SoftStopChanged { pending: false });
    assert!(!app.run.stopping);
    assert!(!app.run.soft_stop_pending);
    assert_eq!(app.run.stop_buttons, None);
    assert_eq!(app.status, None);
}

#[test]
fn soft_stop_pending_status() {
    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    let key = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('q'),
        crossterm::event::KeyModifiers::NONE,
    );
    assert_eq!(app.on_key(key), patok_tui::Action::Quit);
    insta::assert_snapshot!(draw(&app, 80, 14));
}

#[test]
fn version_check_flags_only_differing_builds() {
    let mut app = app();
    let engine = app.engine_version.clone();
    app.check_version(&engine);
    assert!(!app.version_mismatch);
    app.check_version("0.0.0-other");
    assert!(app.version_mismatch);
}

#[test]
fn version_mismatch_indicator() {
    let mut app = app();
    app.check_version("0.2.0");
    let screen = draw(&app, 80, 24);
    assert!(
        screen
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Stopped ─ sprint"),
        "{screen}"
    );
    assert!(!screen.contains("restart engine"));
    assert!(!screen.contains("≠"));
}

#[test]
fn matching_versions_show_no_indicator() {
    let mut app = app();
    let engine = app.engine_version.clone();
    app.check_version(&engine);
    assert!(!draw(&app, 80, 14).contains("restart engine"));
}

#[test]
fn planning_chip_and_task_list_update_keep_running_task() {
    let mut app = app();
    app.apply(EngineEvent::PlanningChanged { planning: true });
    assert!(
        draw(&app, 60, 12)
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Running ─ sprint")
    );
    app.run.current_task = Some("T1.2".into());
    app.apply(EngineEvent::TasksChanged {
        tasks: task::parse(&format!("{TASKS}- [ ] T2.1: planned\n")),
    });
    assert_eq!(app.run.tasks.len(), 4);
    assert_eq!(app.run.current_task.as_deref(), Some("T1.2"));
    app.apply(EngineEvent::PlanningChanged { planning: false });
    assert!(
        draw(&app, 60, 12)
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Stopped ─ sprint")
    );
}

#[test]
fn discovery_chip_shows_while_a_round_runs() {
    let mut app = app();
    app.apply(EngineEvent::DiscoveryChanged { discovering: true });
    assert!(
        draw(&app, 60, 12)
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Running ─ sprint")
    );
    app.apply(agent(AgentEvent::Text {
        text: "Scanning the project for follow-up work.".into(),
    }));
    insta::assert_snapshot!(draw(&app, 80, 14));
    app.apply(EngineEvent::DiscoveryChanged { discovering: false });
    assert!(
        draw(&app, 60, 12)
            .lines()
            .next()
            .unwrap()
            .starts_with("─ Stopped ─ sprint")
    );
}

#[test]
fn discovery_blocks_keys_and_its_tasks_reuse_the_new_task_highlight() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_tui::Action;
    let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);

    let mut app = app();
    app.apply(EngineEvent::DiscoveryChanged { discovering: true });
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Action::None
    );
    assert_eq!(
        app.status.as_deref(),
        Some("A discovery round is running; wait for it to finish.")
    );
    // `a` opens the dialog even now (T5.3), but only from the focused task
    // list frame (T74.1); the discovery run moved the focus to the agent
    // output frame, so Tab puts it back on the task list first.
    app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.on_key(key('a')), Action::None);
    assert!(app.dialog_open());
    // Opening the dialog keeps the busy refusal message (SPEC section 14,
    // T20.5): it stays until hidden, replaced or the run it describes ends.
    assert_eq!(
        app.status.as_deref(),
        Some("A discovery round is running; wait for it to finish.")
    );
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.dialog_open());

    // The round's task lands in the list with the same highlight a planner-added task gets.
    app.apply(EngineEvent::TasksChanged {
        tasks: task::parse(&format!("{TASKS}- [ ] D1.1: found by discovery\n")),
    });
    assert!(app.is_new_task("D1.1"));
    assert_eq!(app.run.tasks.len(), 4);
    // The next key press clears the highlight as with planner-added tasks.
    app.on_key(key('j'));
    assert!(!app.is_new_task("D1.1"));
}

/// Markdown-formatted thinking, the same text both recorded provider fixtures carry.
const THINKING_MD: &str = "## Plan\nRead the **task parser**, then:\n- parse the *task lines*\n- fix the `task.rs` fixture\n- run cargo test\nFinally:\n```rust\nlet tasks = parse(&text);\n```\n";

#[test]
fn thinking_renders_as_markdown() {
    let mut app = app();
    app.apply(EngineEvent::PhaseChanged {
        phase: Phase::Running,
    });
    app.apply(EngineEvent::TaskStarted {
        id: "T1.2".into(),
        description: "add the parser for task files".into(),
    });
    app.apply(agent(AgentEvent::Thinking {
        text: THINKING_MD.into(),
    }));
    // A 24-row screen: the focused output frame has room for the whole thinking
    // block (a 14-row one clips it to its last lines).
    let screen = draw(&app, 80, 24);
    // The markdown syntax itself is gone; only the rendered structure is left.
    assert!(!screen.contains("## Plan"));
    assert!(!screen.contains("**task parser**"));
    assert!(!screen.contains("```"));
    assert!(screen.contains("Plan"));
    assert!(screen.contains("- run cargo test"));
    assert!(screen.contains("let tasks = parse(&text);"));
    insta::assert_snapshot!(screen);
}

#[test]
fn thinking_renders_the_same_regardless_of_provider() {
    // Both providers normalise their recorded thinking streams into the same events,
    // so the rendered screen cannot depend on the provider.
    let mut claude = patok_providers::claude::StreamParser::default();
    let claude_events: Vec<AgentEvent> =
        include_str!("../../patok-providers/tests/fixtures/claude-thinking.jsonl")
            .lines()
            .flat_map(|line| claude.parse(line).events)
            .collect();
    let mut vibe = patok_providers::vibe::StreamParser;
    let vibe_events: Vec<AgentEvent> =
        include_str!("../../patok-providers/tests/fixtures/vibe-thinking.jsonl")
            .lines()
            .flat_map(|line| vibe.parse(line).events)
            .collect();

    let thinking = |events: &[AgentEvent]| -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Thinking { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        thinking(&claude_events),
        thinking(&vibe_events),
        "both providers must normalise to the same thinking event"
    );

    let screen = |events: Vec<AgentEvent>| {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        for event in events {
            app.apply(agent(event));
        }
        draw(&app, 80, 14)
    };
    let claude_screen = screen(
        thinking(&claude_events)
            .into_iter()
            .map(|text| AgentEvent::Thinking { text })
            .collect(),
    );
    let vibe_screen = screen(
        thinking(&vibe_events)
            .into_iter()
            .map(|text| AgentEvent::Thinking { text })
            .collect(),
    );
    assert_eq!(claude_screen, vibe_screen);
}

mod dialog {
    use super::*;
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_core::event::NoticeLevel;
    use patok_tui::{Action, DialogKind};

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn open() -> App {
        let mut app = app();
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        app
    }

    fn planner_running() -> App {
        let mut app = open();
        type_text(&mut app, "add a login page");
        // Tick "Use agent to add": the unchecked submit is a plain append.
        press(&mut app, KeyCode::Tab);
        assert_eq!(
            ctrl(&mut app, 's'),
            Action::SubmitTasks("add a login page".into())
        );
        app.on_tasks_submitted();
        // The engine announces the run's agent before the planning flag flips (T69.1).
        app.apply(EngineEvent::AgentChanged {
            agent: "planner".into(),
            started_ms: 0,
        });
        app.apply(EngineEvent::PlanningChanged { planning: true });
        app.apply(agent(AgentEvent::Text {
            text: "Reading TASKS.md to see what exists.".into(),
        }));
        app.apply(agent(AgentEvent::ToolUse {
            name: "Edit".into(),
            input: "TASKS.md".into(),
        }));
        app
    }

    #[test]
    fn dialog_is_large_centered_and_inside_the_screen() {
        for (w, h) in [(200u16, 60u16), (50, 12)] {
            let screen = ratatui::layout::Rect::new(0, 0, w, h);
            let rect = patok_tui::dialog_area(screen);
            assert!(screen.contains(ratatui::layout::Position::new(rect.x, rect.y)));
            assert!(
                rect.right() <= w && rect.bottom() <= h,
                "{rect:?} in {w}x{h}"
            );
            if w >= 200 {
                assert!(rect.width > 140 && rect.height > 14 && rect.height >= 48);
            } else {
                assert_eq!((rect.width, rect.height), (w, h));
            }
            assert!(rect.width >= 60.min(w) && rect.height >= 20.min(h));
            assert!(rect.x.abs_diff(w - rect.right()) <= 1);
            assert!(rect.y.abs_diff(h - rect.bottom()) <= 1);
            // Rendering into the same size must not panic.
            draw(&open(), w, h);
        }
    }

    /// T74.1: `a` is the task list frame's key -- it opens the dialog only
    /// while that frame has the focus, and the agent output frame ignores it.
    #[test]
    fn a_opens_the_dialog_only_from_the_focused_task_list_frame() {
        // Idle: the task list frame has the focus, so `a` opens the dialog.
        let mut app = self::app();
        assert_eq!(app.focus, patok_tui::FrameFocus::Tasks);
        assert_eq!(press(&mut app, KeyCode::Char('a')), Action::None);
        assert!(app.dialog_open());

        // A run moves the focus to the agent output frame: the same key is a
        // strict no-op there -- no dialog, no status message.
        let mut app = self::app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        assert_eq!(app.focus, patok_tui::FrameFocus::Output);
        assert_eq!(press(&mut app, KeyCode::Char('a')), Action::None);
        assert!(!app.dialog_open());
        assert!(app.status.is_none());
        // The ignored key does not swallow pane focus toggling: Tab still
        // flips the focus, and from the focused task list frame `a` opens the
        // dialog even though the run is busy (T5.3), with no status message.
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, patok_tui::FrameFocus::Tasks);
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        assert!(app.status.is_none());
        press(&mut app, KeyCode::Esc);
        assert!(!app.dialog_open());

        // End to end from the focused task list frame: typing, validation,
        // and the submit flow are unchanged behind the new gate.
        let mut app = self::app();
        assert_eq!(app.focus, patok_tui::FrameFocus::Tasks);
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        type_text(&mut app, "add a login page");
        // Tick "Use agent to add": the unchecked submit is a plain append.
        press(&mut app, KeyCode::Tab);
        assert_eq!(
            ctrl(&mut app, 's'),
            Action::SubmitTasks("add a login page".into())
        );
        app.on_tasks_submitted();
        assert!(!app.dialog_open());
        assert_eq!(app.focus, patok_tui::FrameFocus::Output);
    }

    /// T5.4: `i` (the former inject key) is unbound: on the focused task
    /// list it does nothing -- no dialog, no modal, no status message.
    #[test]
    fn i_is_unbound_in_the_task_list_frame() {
        let mut app = self::app();
        assert_eq!(app.focus, patok_tui::FrameFocus::Tasks);
        assert_eq!(press(&mut app, KeyCode::Char('i')), Action::None);
        assert!(!app.dialog_open());
        assert!(app.status.is_none());
    }

    /// T5.2: confirming the add dialog with the checkbox unchecked returns the
    /// typed text as an `InjectTask` action -- a plain file append by the driver -- so no
    /// agent session begins: the returned action is the only non-`None`
    /// effect and is none of the session-starting variants (`SubmitTasks`,
    /// `StartBuild`, `RunDiscovery`).
    #[test]
    fn plain_add_appends_the_typed_line_with_no_agent_run() {
        // Ctrl+S submits through the same path as the Submit button.
        let mut app = self::app();
        press(&mut app, KeyCode::Char('a'));
        type_text(&mut app, "- [ ] T78.1: Polish the README");
        assert_eq!(
            ctrl(&mut app, 's'),
            Action::InjectTask("- [ ] T78.1: Polish the README".into())
        );
        // The driver confirmed the append: the dialog closes, the input
        // clears, and the task list frame keeps the focus (contrast with the
        // add flow's move to the output frame).
        app.on_task_added();
        assert!(!app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "");
        assert_eq!(app.focus, patok_tui::FrameFocus::Tasks);

        // Enter confirms through the same path.
        let mut app = self::app();
        press(&mut app, KeyCode::Char('a'));
        type_text(&mut app, "- [ ] T78.1: Polish the README");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Action::InjectTask("- [ ] T78.1: Polish the README".into())
        );

        // A failed append keeps the dialog open on the input with the error.
        let mut app = self::app();
        press(&mut app, KeyCode::Char('a'));
        type_text(&mut app, "- [ ] T78.1: Polish the README");
        assert_eq!(
            ctrl(&mut app, 's'),
            Action::InjectTask("- [ ] T78.1: Polish the README".into())
        );
        app.on_submit_failed("could not append to TASKS.md: nope".into());
        assert!(app.dialog_open());
        assert_eq!(
            app.dialog.status.as_deref(),
            Some("could not append to TASKS.md: nope")
        );
    }

    /// T77.1: the add dialog's plain add confirms while the loop is running
    /// -- no busy state refuses the key or the confirm -- and the new task appears
    /// in the list as soon as the engine's task-list change arrives; at the
    /// engine level (the mid-build engine test) it runs as the next task
    /// once the current one finishes.
    #[test]
    fn plain_add_confirms_while_the_loop_is_running() {
        let mut app = self::app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        assert_eq!(app.focus, patok_tui::FrameFocus::Output);
        // Tab back to the task list frame, press `a`, type, confirm -- all
        // mid-run, with no busy refusal anywhere.
        press(&mut app, KeyCode::Tab);
        assert_eq!(press(&mut app, KeyCode::Char('a')), Action::None);
        assert!(app.dialog_open());
        assert_eq!(app.dialog.kind, DialogKind::Add);
        assert!(app.status.is_none(), "no busy refusal blocks the modal");
        type_text(&mut app, "- [ ] T79.1: Polish the inject path");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Action::InjectTask("- [ ] T79.1: Polish the inject path".into())
        );
        // The confirm returns success even while a session is active: the
        // dialog closes only once the driver reports the engine's acceptance.
        assert!(app.dialog_open());
        app.on_task_added();
        assert!(!app.dialog_open());
        assert_eq!(app.focus, patok_tui::FrameFocus::Tasks);
        // The engine's immediate reconcile broadcasts the new line: it
        // appears in the list without waiting for the next poll cycle.
        app.apply(EngineEvent::TasksChanged {
            tasks: task::parse("- [ ] T79.1: Polish the inject path\n"),
        });
        assert!(app.run.tasks.iter().any(|t| t.id == "T79.1" && !t.done));
    }

    #[test]
    fn empty_dialog() {
        insta::assert_snapshot!(draw(&open(), 80, 24));
    }

    #[test]
    fn use_agent_defaults_unchecked() {
        assert!(!open().dialog.use_agent);
    }

    #[test]
    fn tab_toggles_use_agent_and_session_remembers_it() {
        let mut app = open();
        type_text(&mut app, "abc");
        press(&mut app, KeyCode::Tab);
        assert!(app.dialog.use_agent);
        assert_eq!(app.dialog.editor.text(), "abc");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        assert!(app.dialog.use_agent);
        press(&mut app, KeyCode::Tab);
        assert!(!app.dialog.use_agent);
    }

    #[test]
    fn shift_tab_toggles_use_agent() {
        let mut app = open();
        press(&mut app, KeyCode::BackTab);
        assert!(app.dialog.use_agent);
        app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
        assert!(!app.dialog.use_agent);
    }

    #[test]
    fn busy_dialog_forces_agent_unchecked() {
        let mut app = open();
        press(&mut app, KeyCode::Tab);
        assert!(app.dialog.use_agent);
        press(&mut app, KeyCode::Esc);
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        let text = draw(&app, 80, 24);
        assert!(text.contains("[ ] Use agent to add"), "{text}");
        assert!(text.contains(patok_tui::AGENT_BUSY_HINT.trim()), "{text}");
        assert!(app.dialog.use_agent, "the stored preference is kept");
        type_text(&mut app, "busy add");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Action::InjectTask("busy add".into())
        );
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Startup,
        });
        let text = draw(&app, 80, 24);
        assert!(text.contains("[x] Use agent to add"), "{text}");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Action::SubmitTasks("busy add".into())
        );
    }

    #[test]
    fn dialog_busy_agent_disabled() {
        let mut app = self::app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn dialog_use_agent_checked() {
        let mut app = open();
        press(&mut app, KeyCode::Tab);
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn dialog_with_text() {
        let mut app = open();
        type_text(&mut app, "add a login page");
        app.on_paste("\n");
        type_text(&mut app, "and a logout button");
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn edit_modal_prefilled() {
        let mut app = self::app();
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.dialog.kind, DialogKind::Edit);
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn edit_modal_error() {
        let mut app = self::app();
        press(&mut app, KeyCode::Char('e'));
        app.on_submit_failed(
            "could not edit task T1.2: task T1.2 is completed and cannot be edited".into(),
        );
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn accepted_submit_closes_the_dialog_and_focuses_the_output_frame() {
        let mut app = open();
        type_text(&mut app, "add a login page");
        // Tick "Use agent to add": the unchecked submit is a plain append.
        press(&mut app, KeyCode::Tab);
        assert_eq!(
            ctrl(&mut app, 's'),
            Action::SubmitTasks("add a login page".into())
        );
        app.on_tasks_submitted();
        assert!(!app.dialog_open(), "the accepted submit closes the modal");
        assert_eq!(app.focus, patok_tui::FrameFocus::Output);
        assert_eq!(app.dialog.editor.text(), "");
    }

    /// Enter submits the dialog through the same path as the Submit button
    /// (T41.1): with the agent box checked the typed text goes out as an
    /// `AddTasks` command; unchecked (T5.2) it is a plain inject with the lines
    /// collapsed into one.
    #[test]
    fn enter_submits_non_empty_input_through_addtasks() {
        let mut app = open();
        type_text(&mut app, "add a login page");
        press(&mut app, KeyCode::Tab);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Action::SubmitTasks("add a login page".into())
        );
        app.on_tasks_submitted();
        assert!(!app.dialog_open(), "the accepted submit closes the modal");
        assert_eq!(app.focus, patok_tui::FrameFocus::Output);
        assert_eq!(app.dialog.editor.text(), "");

        // A multi-line input submits every line, not just the cursor's:
        // collapsed into one unchecked, verbatim to the planner checked.
        let mut app = open();
        type_text(&mut app, "first line");
        app.on_paste("\n");
        type_text(&mut app, "second line");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Action::InjectTask("first line second line".into())
        );
        press(&mut app, KeyCode::Tab);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Action::SubmitTasks("first line\nsecond line".into())
        );
    }

    /// A pasted line break lands at the cursor mid-text, after pasted text and
    /// at the very end, and Backspace joins the halves back over the newline
    /// (T62.1).
    #[test]
    fn a_pasted_line_break_round_trips_with_backspace() {
        // Mid-text: the line splits at the cursor and the cursor lands at the
        // new line's start.
        let mut app = open();
        type_text(&mut app, "abcdef");
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.dialog.editor.cursor(), 3);
        app.on_paste("\n");
        assert!(app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "abc\ndef");
        assert_eq!(
            app.dialog.editor.cursor(),
            4,
            "the cursor sits at the new line's start"
        );
        // Backspace over the newline joins the halves back to the original.
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.dialog.editor.text(), "abcdef");
        assert_eq!(
            app.dialog.editor.cursor(),
            3,
            "the cursor returns to the join point"
        );

        // After pasted text: the line break splits at the cursor, and
        // Backspace round-trips the same way.
        let mut app = open();
        app.on_paste("one two");
        press(&mut app, KeyCode::Left);
        app.on_paste("\n");
        assert_eq!(app.dialog.editor.text(), "one tw\no");
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.dialog.editor.text(), "one two");
        assert_eq!(app.dialog.editor.cursor(), 6);

        // At the very end: the newline appends and typing continues below it.
        let mut app = open();
        type_text(&mut app, "end");
        app.on_paste("\n");
        assert_eq!(app.dialog.editor.text(), "end\n");
        type_text(&mut app, "tail");
        assert_eq!(app.dialog.editor.text(), "end\ntail");
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.dialog.editor.text(), "endtail");
        assert_eq!(app.dialog.editor.cursor(), 3);
    }

    /// Enter on an empty input refuses inline; the dialog stays open (T41.1).
    #[test]
    fn enter_on_empty_input_keeps_the_inline_refusal() {
        let mut app = open();
        assert_eq!(app.dialog.editor.text(), "");
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(app.dialog_open(), "the dialog stays open");
        assert_eq!(
            app.dialog.status.as_deref(),
            Some("Nothing to submit -- type a request first.")
        );
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    /// The watermark hint shows only while the input is empty (T41.1): the
    /// first typed character replaces it, and clearing the input brings it
    /// back. It is never part of the typed text.
    #[test]
    fn watermark_shows_only_while_the_input_is_empty() {
        let mut app = open();
        assert!(app.dialog.editor.text().is_empty());
        assert!(
            draw(&app, 80, 24).contains(patok_tui::DIALOG_WATERMARK),
            "the empty input shows the watermark"
        );
        // Typing replaces it; the typed text carries no watermark.
        type_text(&mut app, "hi");
        assert_eq!(app.dialog.editor.text(), "hi");
        assert!(
            !draw(&app, 80, 24).contains(patok_tui::DIALOG_WATERMARK),
            "the watermark is gone once text is typed"
        );
        // Clearing the input brings it back.
        ctrl(&mut app, 'u');
        assert!(app.dialog.editor.text().is_empty());
        assert!(
            draw(&app, 80, 24).contains(patok_tui::DIALOG_WATERMARK),
            "the watermark returns on the cleared input"
        );
    }

    #[test]
    fn planner_running_on_the_dashboard() {
        let app = planner_running();
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("─ Running ─"), "{screen}");
        assert!(screen.contains(" Planner "), "{screen}");
        assert!(
            screen.contains("Reading TASKS.md to see what exists."),
            "{screen}"
        );
        // The run's own notice no longer appears in the status bar; the
        // strip keeps the planning chips and the menu hint (T139.1).
        let bottom = screen.lines().last().unwrap();
        assert!(bottom.contains(" [ m ] menu"), "{screen}");
        assert!(!bottom.contains("running..."), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn planner_finished_on_the_dashboard() {
        let mut app = planner_running();
        app.apply(EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: "2 tasks added.".into(),
        });
        app.apply(EngineEvent::TasksChanged {
            tasks: task::parse(&format!(
                "{TASKS}## Group 2\n- [ ] T2.1: login page\n- [ ] T2.2: logout button\n"
            )),
        });
        app.apply(EngineEvent::PlanningChanged { planning: false });
        // The outcome lives only in the output frame; the bottom status area is
        // back to its normal content (T29.1).
        assert_eq!(app.status, None);
        assert!(app.is_new_task("T2.1"), "the new tasks are highlighted");
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("2 tasks added."), "{screen}");
        let bottom = screen.lines().last().unwrap();
        assert!(!bottom.contains(" a add "), "{screen}");
        assert!(bottom.contains(" menu"), "{screen}");
        // The add-tasks chip is gone from the strip (T73.1); the shorter
        // strip fits an 80-column line whole, through the menu chip.
        assert!(bottom.ends_with("[ m ] menu"), "{screen}");
        assert!(!bottom.contains("Added 2 tasks"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn planner_error_on_the_dashboard() {
        let mut app = planner_running();
        app.apply(EngineEvent::Notice {
            level: NoticeLevel::Error,
            text: "planner result rejected: task T1.1 was modified; restored".into(),
        });
        app.apply(EngineEvent::PlanningChanged { planning: false });
        assert_eq!(app.status, None);
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("planner result rejected"), "{screen}");
        let bottom = screen.lines().last().unwrap();
        assert!(bottom.contains(" menu"), "{screen}");
        assert!(!bottom.contains(" a add "), "{screen}");
        assert!(!bottom.contains("planner result rejected"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    /// The other status messages keep rendering in the message frame above
    /// the button bar: the busy refusal during a run and the quit message
    /// after it (T29.1, T20.1) -- and the button bar keeps its buttons while
    /// a message shows.
    #[test]
    fn other_status_messages_render_in_the_message_frame() {
        let mut app = planner_running();
        // Enter while the planner runs refuses with a message in the frame
        // above the button bar, which keeps its buttons.
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        let screen = draw(&app, 80, 24);
        assert!(
            screen.contains("The planner is already running."),
            "{screen}"
        );
        assert!(screen.contains("┌ Message "), "{screen}");
        let bottom = screen.lines().last().unwrap();
        assert!(bottom.contains(" [ m ] menu"), "{screen}");
        // Once the run ends the message frame is gone and the bottom line is
        // the key-hint strip again, not the run's outcome.
        app.apply(EngineEvent::Notice {
            level: NoticeLevel::Info,
            text: "1 task added.".into(),
        });
        app.apply(EngineEvent::PlanningChanged { planning: false });
        assert_eq!(app.status, None);
        let screen = draw(&app, 80, 24);
        assert!(!screen.contains("┌ Message "), "{screen}");
        let bottom = screen.lines().last().unwrap();
        assert!(bottom.contains(" menu"), "{screen}");
        assert!(!bottom.contains(" a add "), "{screen}");
        assert!(!bottom.contains("1 task added."), "{screen}");
        // The quit message lands in the message frame too (a quit from idle
        // uses the NOW scope: the engine stops and the app exits).
        assert_eq!(press(&mut app, KeyCode::Char('q')), Action::Interrupt);
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("Stopping the engine..."), "{screen}");
        assert!(screen.contains("┌ Message "), "{screen}");
        let bottom = screen.lines().last().unwrap();
        assert!(bottom.contains(" [ m ] menu"), "{screen}");
    }

    #[test]
    fn command_error_keeps_the_input() {
        let mut app = open();
        type_text(&mut app, "do it");
        press(&mut app, KeyCode::Tab);
        assert!(matches!(ctrl(&mut app, 's'), Action::SubmitTasks(_)));
        app.on_submit_failed("a build is running".into());
        assert_eq!(app.dialog.editor.text(), "do it");
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn typing_editing_and_submitting() {
        let mut app = open();
        type_text(&mut app, "abc");
        press(&mut app, KeyCode::Backspace);
        app.on_paste("\n");
        type_text(&mut app, "d");
        assert_eq!(app.dialog.editor.text(), "ab\nd");
        // Dialog keys do not leak to the shell: `q` is text, not quit.
        type_text(&mut app, "q");
        assert!(!app.run.stopping);
        app.on_paste("x\r\ny");
        assert_eq!(app.dialog.editor.text(), "ab\ndqx\ny");
        ctrl(&mut app, 'u');
        assert_eq!(app.dialog.editor.text(), "");
    }

    fn key_with(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.on_key(KeyEvent::new(code, modifiers));
    }

    #[test]
    fn left_right_home_end_and_editing_at_the_cursor() {
        let mut app = open();
        type_text(&mut app, "héllo");
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.dialog.editor.cursor(), 3);
        type_text(&mut app, "ü");
        assert_eq!(app.dialog.editor.text(), "hélülo");
        for _ in 0..3 {
            press(&mut app, KeyCode::Backspace);
        }
        assert_eq!(app.dialog.editor.text(), "hlo");
        press(&mut app, KeyCode::Delete);
        assert_eq!(app.dialog.editor.text(), "ho");
        press(&mut app, KeyCode::Home);
        assert_eq!(app.dialog.editor.cursor(), 0);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.dialog.editor.text(), "ho");
        app.on_paste("日本\n");
        assert_eq!(app.dialog.editor.text(), "日本\nho");
        assert_eq!(app.dialog.editor.cursor(), 3);
        press(&mut app, KeyCode::End);
        assert_eq!(app.dialog.editor.cursor(), 5);
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.dialog.editor.cursor(), 5);
        press(&mut app, KeyCode::Home);
        assert_eq!(app.dialog.editor.cursor(), 3);
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::End);
        assert_eq!(app.dialog.editor.cursor(), 2);
        app.on_paste("\n");
        assert_eq!(app.dialog.editor.text(), "日本\n\nho");
        ctrl(&mut app, 'u');
        assert_eq!(
            (app.dialog.editor.text(), app.dialog.editor.cursor()),
            ("", 0)
        );
    }

    #[test]
    fn word_movement() {
        let mut app = open();
        type_text(&mut app, "one  two three");
        key_with(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(app.dialog.editor.cursor(), 9);
        key_with(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(app.dialog.editor.cursor(), 5);
        key_with(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
        key_with(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(app.dialog.editor.cursor(), 0);
        key_with(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(app.dialog.editor.cursor(), 3);
        key_with(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(app.dialog.editor.cursor(), 8);
    }

    #[test]
    fn up_down_between_lines_keep_the_column() {
        let mut app = open();
        app.on_paste("abcdef\nab\nabcdef");
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.dialog.editor.cursor(), 14);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.dialog.editor.cursor(), 9, "clamped to the short line");
        press(&mut app, KeyCode::Up);
        assert_eq!(app.dialog.editor.cursor(), 4, "the column is remembered");
        press(&mut app, KeyCode::Up);
        assert_eq!(app.dialog.editor.cursor(), 4, "no row above");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.dialog.editor.cursor(), 14);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.dialog.editor.cursor(), 14);
    }

    #[test]
    fn up_down_between_wrapped_rows() {
        let mut app = open();
        app.dialog.editor.set_width(5);
        app.on_paste("abcdefghijkl");
        // Rows: abcde / fghij / kl
        assert_eq!(app.dialog.editor.cursor(), 12);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.dialog.editor.cursor(), 7);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.dialog.editor.cursor(), 2);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.dialog.editor.cursor(), 12);
    }

    #[test]
    fn long_text_scrolls_to_keep_the_cursor_visible() {
        let mut app = open();
        let text = (1..=30)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.on_paste(&text);
        assert!(draw(&app, 80, 24).contains("line 30"));
        for _ in 0..29 {
            press(&mut app, KeyCode::Up);
        }
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("line 1"));
        assert!(!screen.contains("line 30"));
    }

    /// The dialog input's first cell on an 80x24 screen.
    fn input_origin() -> (u16, u16) {
        let area = patok_tui::dialog_area(ratatui::layout::Rect::new(0, 0, 80, 24));
        (area.x + 1, area.y + 1)
    }

    #[test]
    fn block_cursor_renders_on_the_right_cell() {
        use patok_tui::Theme;
        use ratatui::style::Color;
        let (x0, y0) = input_origin();
        // The block cursor's style (the cell may carry an underline colour
        // reset the Paragraph renderer adds): the highlighted-text foreground
        // with no accent background (T138.1). The colours come from the theme,
        // so this test follows any future cursor restyling.
        let is_block = |cell: &ratatui::buffer::Cell| {
            cell.style().fg == Some(Theme::DARK.highlighted_text)
                && cell.style().bg != Some(Theme::DARK.accent)
        };
        let is_plain = |cell: &ratatui::buffer::Cell| {
            matches!(cell.style().fg, None | Some(Color::Reset))
                && matches!(cell.style().bg, None | Some(Color::Reset))
        };

        // Mid-text: the character under the cursor carries the block style and
        // its neighbours stay plain.
        let mut app = open();
        type_text(&mut app, "hello");
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.dialog.editor.cursor(), 3);
        let buffer = draw_buffer(&app);
        let under = &buffer[(x0 + 3, y0)];
        assert_eq!(under.symbol(), "l");
        assert!(
            is_block(under),
            "the cursor cell is a block: {:?}",
            under.style()
        );
        for (x, symbol) in [(x0 + 1, "e"), (x0 + 4, "o")] {
            let neighbour = &buffer[(x, y0)];
            assert_eq!(neighbour.symbol(), symbol);
            assert!(
                is_plain(neighbour),
                "the neighbour is plain: {:?}",
                neighbour.style()
            );
        }

        // Empty input: the watermark hint fills the first cells in the dim
        // hint colour, and the block cursor is the styled space after it (T41.1).
        let watermark = patok_tui::DIALOG_WATERMARK;
        let width = watermark.chars().count() as u16;
        let buffer = draw_buffer(&open());
        for (i, ch) in watermark.chars().enumerate() {
            let cell = &buffer[(x0 + i as u16, y0)];
            assert_eq!(cell.symbol(), ch.to_string());
            assert_eq!(
                cell.style().fg,
                Some(Theme::DARK.muted_text),
                "the watermark is dim, not typed content: {:?}",
                cell.style()
            );
        }
        assert_eq!(buffer[(x0 + width, y0)].symbol(), " ");
        assert!(is_block(&buffer[(x0 + width, y0)]));

        // Cursor at the end of the text: a styled space after the last letter.
        let mut app = open();
        type_text(&mut app, "ab");
        let buffer = draw_buffer(&app);
        assert_eq!(buffer[(x0, y0)].symbol(), "a");
        assert_eq!(buffer[(x0 + 1, y0)].symbol(), "b");
        assert_eq!(buffer[(x0 + 2, y0)].symbol(), " ");
        assert!(is_block(&buffer[(x0 + 2, y0)]));

        // A wrapped row: the cursor block sits at the end of the last visual
        // row (rows wrap at 69 columns: 0..69 then 69..100).
        let mut app = open();
        app.on_paste(&"x".repeat(100));
        let buffer = draw_buffer(&app);
        assert_eq!(buffer[(x0 + 31, y0 + 1)].symbol(), " ");
        assert!(is_block(&buffer[(x0 + 31, y0 + 1)]));
    }

    #[test]
    fn letters_stay_in_place_while_the_cursor_moves() {
        let mut app = open();
        type_text(&mut app, "add a login page");
        let (x0, y0) = input_origin();
        // The first 16 input cells always spell the typed text, whatever the
        // cursor does: the block cursor covers its cell in place instead of
        // inserting a glyph that shifts the letters.
        let check = |app: &App| {
            let buffer = draw_buffer(app);
            let symbols: String = (0..16).map(|i| buffer[(x0 + i, y0)].symbol()).collect();
            assert_eq!(symbols, "add a login page");
            assert!(
                !draw(app, 80, 24).contains('▏'),
                "the thin cursor glyph is gone"
            );
        };
        check(&app);
        for _ in 0..16 {
            press(&mut app, KeyCode::Left);
            check(&app);
        }
        for _ in 0..4 {
            key_with(&mut app, KeyCode::Left, KeyModifiers::CONTROL);
            check(&app);
        }
        for _ in 0..4 {
            key_with(&mut app, KeyCode::Right, KeyModifiers::CONTROL);
            check(&app);
        }
        press(&mut app, KeyCode::Home);
        check(&app);
        press(&mut app, KeyCode::End);
        check(&app);
    }

    #[test]
    fn escape_closes_and_keeps_the_text() {
        let mut app = open();
        type_text(&mut app, "keep me");
        press(&mut app, KeyCode::Esc);
        assert!(!app.dialog_open());
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "keep me");
    }

    #[test]
    fn ctrl_c_detaches_from_the_dialog() {
        let mut app = open();
        assert_eq!(ctrl(&mut app, 'c'), Action::Detach);
    }

    #[test]
    fn planner_output_renders_thinking_as_markdown() {
        let mut app = planner_running();
        app.apply(agent(AgentEvent::Thinking {
            text: super::THINKING_MD.into(),
        }));
        // The main agent output frame renders the planner's thinking as markdown.
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("Read the"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn keys_and_tab_switches_during_a_planner_run_leave_it_going() {
        let mut app = planner_running();
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.focus, patok_tui::FrameFocus::Output);
        assert_eq!(press(&mut app, KeyCode::Tab), Action::None);
        assert_eq!(app.focus, patok_tui::FrameFocus::Tasks);
        assert_eq!(press(&mut app, KeyCode::Tab), Action::None);
        assert_eq!(app.focus, patok_tui::FrameFocus::Output);
        assert!(app.run.planning, "switching the focus leaves the run going");
        assert!(!app.dialog_open(), "the dialog stays closed");
    }

    #[test]
    fn dialog_opens_while_busy_with_agent_disabled() {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        // The key belongs to the task list frame (T74.1), and a run moves the
        // focus to the agent output frame, so it does nothing there.
        press(&mut app, KeyCode::Char('a'));
        assert!(!app.dialog_open());
        assert!(app.status.is_none());
        // From the focused task list frame the dialog opens despite the busy
        // run (T5.3); the agent checkbox ignores Tab.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        assert!(app.status.is_none());
        press(&mut app, KeyCode::Tab);
        assert!(!app.dialog.use_agent);

        let mut app = self::app();
        app.apply(EngineEvent::PlanningChanged { planning: true });
        // The event sets no status any more (T139.1); the key itself adds
        // nothing to it either.
        assert_eq!(app.status, None);
        press(&mut app, KeyCode::Char('a'));
        assert!(!app.dialog_open());
        assert_eq!(app.status, None);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        assert_eq!(app.status, None);
        // Enter inside the dialog goes to the dialog, so close it first; on
        // the main screen Enter keeps its busy refusal.
        press(&mut app, KeyCode::Esc);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert_eq!(
            app.status.as_deref(),
            Some("The planner is already running.")
        );
    }

    #[test]
    fn new_tasks_are_highlighted_until_the_next_key() {
        let mut app = app();
        app.apply(EngineEvent::TasksChanged {
            tasks: task::parse(&format!("{TASKS}- [ ] T2.1: planned\n")),
        });
        assert!(app.is_new_task("T2.1"));
        assert!(!app.is_new_task("T1.2"));
        press(&mut app, KeyCode::Char('j'));
        assert!(!app.is_new_task("T2.1"));
    }

    /// The Submit button hint shows the real binding (Enter, T41.1) and no
    /// Ctrl+S wording survives anywhere in the rendered dialog or its status
    /// line (T44.1).
    #[test]
    fn submit_button_hint_shows_enter_and_no_ctrl_s() {
        // Empty input: the primary label is Submit.
        let screen = draw(&open(), 80, 24);
        assert!(screen.contains("[ Enter ] Submit"), "{screen}");
        assert!(screen.contains("[ Esc ] Close"), "{screen}");
        assert!(!screen.contains("Ctrl+S"), "{screen}");

        // Typed input: the primary label is Submit.
        let mut app = open();
        type_text(&mut app, "add a login page");
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("[ Enter ] Submit"), "{screen}");
        assert!(!screen.contains("Ctrl+S"), "{screen}");

        // The inline refusal keeps the hint and adds no Ctrl+S to the status line.
        let mut app = open();
        press(&mut app, KeyCode::Enter);
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("Nothing to submit"), "{screen}");
        assert!(!screen.contains("Ctrl+S"), "{screen}");
    }

    /// The dialog's buttons are the settings overlay's button widget (T44.1):
    /// the same " [ key ] " bracket marker, padding and theme colour -- every
    /// covered cell's style equals the overlay's own [ x ] marker's style.
    #[test]
    fn dialog_buttons_wear_the_settings_overlay_button_style() {
        use patok_tui::Theme;
        use ratatui::style::{Color, Modifier, Style};

        // The styles of every cell covered by `needle` in the buffer.
        let styles = |buffer: &ratatui::buffer::Buffer, needle: &str| -> Vec<Style> {
            for y in 0..buffer.area.height {
                let row: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect();
                if let Some(at) = row.find(needle) {
                    // Box-drawing rows are multi-byte, so byte offsets are not
                    // columns: count the characters before the match.
                    let x = row[..at].chars().count() as u16;
                    let len = needle.chars().count() as u16;
                    return (x..x + len).map(|i| buffer[(i, y)].style()).collect();
                }
            }
            panic!("{needle:?} not found in the buffer");
        };

        // The overlay's own close button is the reference style: the theme's
        // close colour, no background, no bold.
        let mut overlay = app();
        press(&mut overlay, KeyCode::Char('?'));
        assert!(overlay.settings_open());
        let close = styles(&draw_buffer(&overlay), "[ x ]");
        assert!(
            close.iter().all(|style| {
                style.fg == Some(Theme::DARK.highlighted_text)
                    && matches!(style.bg, None | Some(Color::Reset))
                    && !style.add_modifier.contains(Modifier::BOLD)
            }),
            "the overlay's [ x ] wears the theme's close colour: {close:?}"
        );
        let reference = close[0];

        // The dialog's buttons wear exactly that style, cell for cell.
        // (Typed text makes the Enter button active; blank, it is dimmed.)
        let mut dialog = open();
        type_text(&mut dialog, "x");
        let buffer = draw_buffer(&dialog);
        for style in styles(&buffer, "[ Enter ]") {
            assert_eq!(style, reference);
        }
        for style in styles(&buffer, "[ Esc ]") {
            assert_eq!(style, reference);
        }
    }

    /// The dialog's bottom line shows its hints without brackets, in the
    /// low-emphasis footer colour -- never the button accent -- with no
    /// line-break hint, and the buttons on the same row (the tail hint gives
    /// up its width first, T59.1).
    #[test]
    fn dialog_footer_hints_wear_the_muted_colour() {
        use patok_tui::Theme;

        let buffer = draw_buffer(&open());
        let needle = "Ctrl+U clear";
        let mut found = None;
        for y in 0..buffer.area.height {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect();
            if let Some(at) = row.find(needle) {
                found = Some((y, row, at));
                break;
            }
        }
        let (y, row, at) = found.expect("the footer names the clear hint");
        assert!(!row.contains("[ Ctrl+U"), "a hint wears no brackets");
        assert!(!row.contains("line break"), "{row}");
        assert!(!row.contains("Alt-Enter"), "{row}");
        assert!(row.contains("[ Enter ]"), "{row}");
        assert!(row.contains("[ Esc ]"), "{row}");
        let x = row[..at].chars().count() as u16;
        for i in x..x + needle.chars().count() as u16 {
            let style = buffer[(i, y)].style();
            assert_eq!(
                style.fg,
                Some(Theme::DARK.muted_text),
                "the hint wears the low-emphasis footer colour"
            );
            assert_ne!(
                style.fg,
                Some(Theme::DARK.highlighted_text),
                "the hint never wears the button accent"
            );
        }
    }
}

/// The startup scenarios and the scenario-driven submit
///.
mod explore {
    use super::*;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use patok_config::SettingValue;
    use patok_core::scenario::{ProjectScan, Scenario, SpecState, TaskFileState};
    use patok_tui::{Action, FrameFocus, QueueRun, footer_button_rects};

    /// An app whose task queue is `tasks`.
    fn app_with(tasks: &str) -> App {
        App::new(snapshot(tasks).build(), "0.1.0".into())
    }

    /// Project facts for one scenario.
    fn status(has_code: bool, task_file: TaskFileState, spec: SpecState) -> ProjectScan {
        ProjectScan {
            has_code,
            task_file,
            spec,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn open_dialog(app: &mut App) {
        app.on_key(key(KeyCode::Char('a')));
        assert!(app.dialog_open(), "the dialog must be open");
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
    }

    fn submit(app: &mut App) -> Action {
        app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
    }

    #[test]
    fn explore_empty_project() {
        let mut app = app_with("");
        app.project_status = status(false, TaskFileState::Missing, SpecState::Missing);
        assert_eq!(app.scenario(), Scenario::EmptyProject);
        let screen = draw(&app, 80, 14);
        assert!(!screen.contains("Start a new project"), "{screen}");
        assert!(!screen.contains("not a git repo"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn explore_needs_queue() {
        let mut app = app_with("");
        app.project_status = status(true, TaskFileState::Missing, SpecState::Content);
        assert_eq!(app.scenario(), Scenario::NeedsQueue);
        let screen = draw(&app, 80, 14);
        assert!(
            !screen.contains("Code found, but no task queue exists yet."),
            "{screen}"
        );
        assert!(
            !screen.contains("SPEC.md found · Task queue: missing"),
            "{screen}"
        );
        assert!(!screen.contains("main · 3 dirty · no remote"), "{screen}");
        assert!(!screen.contains("Last commit: abc1234"), "{screen}");
    }

    #[test]
    fn explore_queue_ready() {
        let mut app = app_with(TASKS);
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        assert_eq!(app.scenario(), Scenario::QueueReady);
        let screen = draw(&app, 80, 14);
        assert!(!screen.contains("Work is ready to continue."), "{screen}");
        assert!(!screen.contains("Tasks: 1/3 complete · 2 left"), "{screen}");
        assert!(!screen.contains("main · 1 dirty · origin"), "{screen}");
        assert!(
            !screen.contains("Next: T1.2 add the parser for task files"),
            "{screen}"
        );
    }

    #[test]
    fn explore_queue_complete() {
        let mut app = app_with("- [x] T1.1: first done\n- [x] T1.2: second done\n");
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        app.status = Some("transient warning".into());
        assert_eq!(app.scenario(), Scenario::QueueComplete);
        let screen = draw(&app, 80, 14);
        assert!(
            !screen.contains("Current task queue is complete."),
            "{screen}"
        );
        // The transient warning shows in the message frame above the button
        // bar (T20.1) -- at 14 rows the view is compact, so the unfocused
        // message frame is its one rule line with the start of the text and
        // the [x] button at the right end (T20.4).
        assert!(screen.contains("transient warning"), "{screen}");
        let area = app.layout.message_area.get();
        assert_eq!(area.height, 1, "{area:?}");
        let line = screen.lines().nth(area.y as usize).unwrap();
        assert!(line.contains("transient warning"), "{line:?}");
        assert!(line.ends_with("[ x ] ─"), "{line:?}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn the_app_opens_with_the_task_list_focused_and_tab_switches_the_focus() {
        let mut app = app_with(TASKS);
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        assert_eq!(app.focus, FrameFocus::Tasks, "idle opens on the task list");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, FrameFocus::Output);
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, FrameFocus::Tasks);
    }

    #[test]
    fn shift_tab_flips_the_run_mode_both_ways() {
        let mut app = app_with(TASKS);
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        // The engine-reported readout defaults to sprint, so the first press
        // flips to continuous.
        assert_eq!(app.run_mode(), "sprint");
        assert_eq!(
            app.on_key(key(KeyCode::BackTab)),
            Action::SetRunMode("continuous".into())
        );
        assert_eq!(
            app.status.as_deref(),
            Some("Run mode switched to continuous.")
        );
        // The driver applied the change and the readout moved, so the next
        // press flips back. Kitty-enhanced terminals report S-Tab as Tab plus
        // SHIFT, so both encodings take the same path.
        app.settings
            .insert("run_mode".into(), SettingValue::Str("continuous".into()));
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)),
            Action::SetRunMode("sprint".into())
        );
        assert_eq!(app.status.as_deref(), Some("Run mode switched to sprint."));
        // A plain Tab keeps switching the frame focus only, never the run mode.
        // The run-mode message is cleared first: while a message is visible
        // Tab cycles through the message frame too (T20.3), which this
        // two-way assertion is not about.
        app.status = None;
        assert_eq!(app.focus, FrameFocus::Tasks);
        assert_eq!(app.on_key(key(KeyCode::Tab)), Action::None);
        assert_eq!(app.focus, FrameFocus::Output);
        assert_eq!(app.on_key(key(KeyCode::Tab)), Action::None);
        assert_eq!(app.focus, FrameFocus::Tasks);
    }

    #[test]
    fn shift_tab_is_swallowed_inside_the_modals() {
        // The add-task dialog.
        let mut app = app_with(TASKS);
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut app);
        assert_eq!(app.on_key(key(KeyCode::BackTab)), Action::None);
        assert!(app.dialog_open(), "the dialog keeps the keyboard");
        assert_eq!(app.run_mode(), "sprint");
        assert_eq!(app.status, None);

        // The settings overlay.
        let mut app = app_with(TASKS);
        assert_eq!(app.on_key(key(KeyCode::Char('?'))), Action::None);
        assert!(app.settings_open());
        assert_eq!(app.on_key(key(KeyCode::BackTab)), Action::None);
        assert!(app.settings_open(), "the overlay keeps the keyboard");
        assert_eq!(app.run_mode(), "sprint");
        assert_eq!(app.status, None);

        // The theme picker modal.
        let mut app = app_with(TASKS);
        assert_eq!(app.on_key(key(KeyCode::Char('t'))), Action::None);
        assert!(app.theme_open());
        assert_eq!(app.on_key(key(KeyCode::BackTab)), Action::None);
        assert!(app.theme_open(), "the picker keeps the keyboard");
        assert_eq!(app.run_mode(), "sprint");

        // The stop dialog (Esc while a build runs).
        let mut app = app_with(TASKS);
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app.on_key(key(KeyCode::Esc));
        assert!(app.stop_open());
        assert_eq!(app.on_key(key(KeyCode::BackTab)), Action::None);
        assert!(app.stop_open(), "the stop dialog keeps the keyboard");
        assert_eq!(app.run_mode(), "sprint");
    }

    #[test]
    fn the_run_mode_chip_follows_the_engine_readout() {
        let mut app = app_with(TASKS);
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        app.settings
            .insert("run_mode".into(), SettingValue::Str("continuous".into()));
        let screen = draw(&app, 80, 14);
        assert!(screen.contains("continuous"), "{screen}");
    }

    #[test]
    fn idle_status_bar_hint_follows_the_task_list() {
        let mut app = app_with(TASKS);
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        let explore = draw(&app, 80, 14);
        let strip = explore.lines().last().unwrap();
        // Pending tasks remain, so Enter starts the build loop (T46.1).
        assert!(strip.contains(" Enter "), "{strip}");
        assert!(strip.contains(" start "), "{strip}");
        assert!(!strip.contains(" run discovery "), "{strip}");
        // The old add-task title wording is gone from the strip.
        assert!(!strip.contains("What do you want to do?"), "{strip}");
        // The add-task chip left the status line with T73.1; the `a` key
        // keeps opening the dialog and the pane hints strip advertises it.
        assert!(!strip.contains(" a "), "{strip}");
        assert!(!strip.contains(" a add "), "{strip}");

        // A complete queue flips the label: Enter runs a discovery round.
        let mut complete = app_with("- [x] T1.1: first done\n- [x] T1.2: second done\n");
        complete.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        let screen = draw(&complete, 80, 14);
        let strip = screen.lines().last().unwrap();
        assert!(strip.contains(" Enter "), "{strip}");
        assert!(strip.contains(" run discovery "), "{strip}");
        assert!(!strip.contains(" start "), "{strip}");

        // An empty task list with project code needs a queue (T5.5): Enter
        // creates it; an empty project still runs a discovery round.
        let mut empty = app_with("");
        empty.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        let screen = draw(&empty, 80, 14);
        let strip = screen.lines().last().unwrap();
        assert!(strip.contains(" Enter "), "{strip}");
        assert!(strip.contains(" create queue "), "{strip}");
        assert!(!strip.contains(" run discovery "), "{strip}");
        let mut blank = app_with("");
        blank.project_status = status(false, TaskFileState::Missing, SpecState::Missing);
        let screen = draw(&blank, 80, 14);
        let strip = screen.lines().last().unwrap();
        assert!(strip.contains(" run discovery "), "{strip}");

        // The leading Enter hint stays while the engine is idle, whatever frame is
        // focused, and leaves once a run starts -- the busy strip shows the
        // Esc stop hint instead.
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, FrameFocus::Output);
        let focused_output = draw(&app, 80, 14);
        let strip = focused_output.lines().last().unwrap();
        assert!(strip.contains(" Enter "), "{strip}");
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        let running = draw(&app, 80, 14);
        let strip = running.lines().last().unwrap();
        assert!(!strip.contains(" Enter "), "{strip}");
        // The running strip shows the Esc stop hint as a real chip (T134.1)
        // beside the menu chip.
        assert!(strip.contains(" Esc "), "{strip}");
        assert!(strip.contains(" stop "), "{strip}");
        assert!(!strip.contains(" stop build "), "{strip}");
        assert!(strip.contains(" m "), "{strip}");
        assert!(strip.contains(" menu"), "{strip}");
    }

    #[test]
    fn the_explore_strip_is_gone_from_the_merged_view() {
        let mut app = app_with(TASKS);
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        // The strip's scenario headline never renders, idle or busy.
        assert!(!draw(&app, 80, 14).contains("Work is ready to continue."));
        app.apply(EngineEvent::PlanningChanged { planning: true });
        assert!(!draw(&app, 80, 14).contains("Work is ready to continue."));
        app.apply(EngineEvent::PlanningChanged { planning: false });
        assert!(!draw(&app, 80, 14).contains("Work is ready to continue."));
    }

    /// T5.5: the add dialog's primary label is "Submit" in every scenario,
    /// blank or typed; the scenario-driven Start/Scan labels are gone.
    #[test]
    fn the_add_dialog_primary_label_is_always_submit() {
        let with_label = |tasks: &str, text: &str| {
            let mut app = app_with(tasks);
            app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
            open_dialog(&mut app);
            type_text(&mut app, text);
            app.primary_label()
        };
        for tasks in ["", TASKS, "- [x] T1.1: done\n"] {
            assert_eq!(with_label(tasks, ""), "Submit", "{tasks:?}");
            assert_eq!(with_label(tasks, "add a login page"), "Submit", "{tasks:?}");
        }
    }

    #[test]
    fn dialog_shows_the_submit_button_and_no_start_when_the_queue_is_ready() {
        let mut app = app_with(TASKS);
        app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut app);
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("Submit"), "{screen}");
        assert!(!screen.contains("Start"), "{screen}");
    }

    /// T5.5: Ctrl+S on blank text is refused inline in every scenario; the
    /// scenario-driven empty submit (brief, bootstrap, start, scan) is gone.
    #[test]
    fn ctrl_s_with_an_empty_input_is_refused_in_every_scenario() {
        let cases = [
            (
                "",
                status(false, TaskFileState::Missing, SpecState::Missing),
            ),
            ("", status(true, TaskFileState::Missing, SpecState::Content)),
            (TASKS, status(true, TaskFileState::Ok, SpecState::Content)),
            (
                "- [x] T1.1: done\n",
                status(true, TaskFileState::Ok, SpecState::Content),
            ),
        ];
        for (tasks, project) in cases {
            let mut app = app_with(tasks);
            app.project_status = project;
            open_dialog(&mut app);
            assert_eq!(submit(&mut app), Action::None, "tasks: {tasks:?}");
            assert!(app.dialog_open(), "tasks: {tasks:?}");
            assert_eq!(
                app.dialog.status.as_deref(),
                Some("Nothing to submit -- type a request first."),
                "tasks: {tasks:?}"
            );
        }
    }

    /// T5.5: the NeedsQueue bootstrap is main-screen Enter, by key and by the
    /// Enter chip, and the hint strip says "create queue".
    #[test]
    fn enter_on_the_main_screen_bootstraps_a_needs_queue_project() {
        let mut app = app_with("");
        app.project_status = status(true, TaskFileState::Missing, SpecState::Content);
        assert_eq!(
            app.on_key(key(KeyCode::Enter)),
            Action::ResearchQueue(QueueRun::Bootstrap)
        );
        assert!(!app.dialog_open());

        // The chip is the key's mouse alias.
        let screen = draw(&app, 80, 14);
        let strip = screen.lines().last().unwrap();
        assert!(strip.contains(" create queue "), "{strip}");
        assert!(!strip.contains(" run discovery "), "{strip}");
        let chip = app.layout.enter_chip.get();
        let clicked = app.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: chip.x + 1,
            row: chip.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(clicked, Action::ResearchQueue(QueueRun::Bootstrap));

        // Without spec content the key refuses in the status bar.
        let mut app = app_with("");
        app.project_status = status(true, TaskFileState::Missing, SpecState::Empty);
        assert_eq!(app.on_key(key(KeyCode::Enter)), Action::None);
        assert!(!app.dialog_open());
        assert_eq!(
            app.status.as_deref(),
            Some("SPEC.md is empty -- describe what you want to build first.")
        );
    }

    #[test]
    fn any_non_empty_input_appends_tasks_in_every_scenario_with_the_agent_checked() {
        for tasks in ["", TASKS, "- [x] T1.1: done\n"] {
            let mut app = app_with(tasks);
            app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
            open_dialog(&mut app);
            type_text(&mut app, "add a login page");
            app.on_key(key(KeyCode::Tab));
            assert_eq!(
                submit(&mut app),
                Action::SubmitTasks("add a login page".into()),
                "tasks: {tasks:?}"
            );
        }
    }

    #[test]
    fn any_non_empty_input_injects_one_line_in_every_scenario_unchecked() {
        for tasks in ["", TASKS, "- [x] T1.1: done\n"] {
            let mut app = app_with(tasks);
            app.project_status = status(true, TaskFileState::Ok, SpecState::Content);
            open_dialog(&mut app);
            type_text(&mut app, "add a login page");
            assert_eq!(
                submit(&mut app),
                Action::InjectTask("add a login page".into()),
                "tasks: {tasks:?}"
            );
        }
    }

    /// Draws (recording the footer rect), then clicks inside the primary
    /// button's rect -- the same hit-test `on_dialog_mouse` performs.
    fn primary_click(app: &mut App) -> Action {
        draw(app, 80, 24);
        let rects = footer_button_rects(
            app.dialog.footer.get(),
            &[("Enter", app.primary_label()), ("Esc", "Close")],
        );
        app.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rects[0].x + 2,
            row: rects[0].y,
            modifiers: KeyModifiers::NONE,
        })
    }

    /// A click on the dialog's primary footer button runs exactly the Enter
    /// key in every dialog kind and scenario (T144.1): the actions and the
    /// app states match, because the driver routes both through the one
    /// shared submit dispatch.
    #[test]
    fn a_primary_button_click_runs_exactly_the_enter_key_in_every_scenario() {
        // The add dialog with typed text (queue-ready facts): the Submit
        // button's click is the Enter key's submit, and the driver's
        // accepted-submit cleanup closes both identically.
        let mut clicked = app_with(TASKS);
        clicked.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut clicked);
        type_text(&mut clicked, "add a login page");
        clicked.on_key(key(KeyCode::Tab));
        assert_eq!(clicked.primary_label(), "Submit");
        assert_eq!(
            primary_click(&mut clicked),
            Action::SubmitTasks("add a login page".into())
        );
        let mut keyed = app_with(TASKS);
        keyed.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut keyed);
        type_text(&mut keyed, "add a login page");
        keyed.on_key(key(KeyCode::Tab));
        assert_eq!(
            keyed.on_key(key(KeyCode::Enter)),
            Action::SubmitTasks("add a login page".into())
        );
        clicked.on_tasks_submitted();
        keyed.on_tasks_submitted();
        for app in [&mut clicked, &mut keyed] {
            assert!(!app.dialog_open());
            assert_eq!(app.focus, FrameFocus::Output);
            assert_eq!(app.dialog.editor.text(), "");
        }

        // The add dialog with an empty input, queue ready (the label renders
        // "Submit"): the Enter key refuses an empty input, so the click does
        // too -- this parity is the controlling requirement ("exactly like
        // pressing Enter").
        let mut clicked = app_with(TASKS);
        clicked.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut clicked);
        assert_eq!(clicked.primary_label(), "Submit");
        assert_eq!(primary_click(&mut clicked), Action::None);
        let mut keyed = app_with(TASKS);
        keyed.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut keyed);
        assert_eq!(keyed.on_key(key(KeyCode::Enter)), Action::None);
        for app in [&mut clicked, &mut keyed] {
            assert!(app.dialog_open());
            assert_eq!(
                app.dialog.status.as_deref(),
                Some("Nothing to submit -- type a request first.")
            );
        }

        // The add dialog with typed text and the checkbox unchecked: the
        // Submit button's click is the Enter key's plain add, and the driver's
        // added cleanup closes both identically with the task list focused.
        let mut clicked = app_with(TASKS);
        clicked.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut clicked);
        type_text(&mut clicked, "- [ ] T78.1: Polish the README");
        assert_eq!(clicked.primary_label(), "Submit");
        assert_eq!(
            primary_click(&mut clicked),
            Action::InjectTask("- [ ] T78.1: Polish the README".into())
        );
        let mut keyed = app_with(TASKS);
        keyed.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut keyed);
        type_text(&mut keyed, "- [ ] T78.1: Polish the README");
        assert_eq!(
            keyed.on_key(key(KeyCode::Enter)),
            Action::InjectTask("- [ ] T78.1: Polish the README".into())
        );
        clicked.on_task_added();
        keyed.on_task_added();
        for app in [&mut clicked, &mut keyed] {
            assert!(!app.dialog_open());
            assert_eq!(app.focus, FrameFocus::Tasks);
            assert_eq!(app.dialog.editor.text(), "");
        }

        // EmptyProject with typed text: the plain add (the brief submit is
        // gone, T5.5), identical on both paths.
        let mut clicked = app_with("");
        clicked.project_status = status(false, TaskFileState::Missing, SpecState::Missing);
        open_dialog(&mut clicked);
        type_text(&mut clicked, "A web service for recipes.");
        assert_eq!(
            primary_click(&mut clicked),
            Action::InjectTask("A web service for recipes.".into())
        );
        let mut keyed = app_with("");
        keyed.project_status = status(false, TaskFileState::Missing, SpecState::Missing);
        open_dialog(&mut keyed);
        type_text(&mut keyed, "A web service for recipes.");
        assert_eq!(
            keyed.on_key(key(KeyCode::Enter)),
            Action::InjectTask("A web service for recipes.".into())
        );

        // NeedsQueue with an empty input: the dialog's click refuses like its
        // Enter; the bootstrap is main-screen Enter now (T5.5).
        let mut clicked = app_with("");
        clicked.project_status = status(true, TaskFileState::Missing, SpecState::Content);
        open_dialog(&mut clicked);
        assert_eq!(primary_click(&mut clicked), Action::None);
        let mut keyed = app_with("");
        keyed.project_status = status(true, TaskFileState::Missing, SpecState::Content);
        open_dialog(&mut keyed);
        assert_eq!(keyed.on_key(key(KeyCode::Enter)), Action::None);
        for app in [&mut clicked, &mut keyed] {
            assert!(app.dialog_open());
            assert_eq!(
                app.dialog.status.as_deref(),
                Some("Nothing to submit -- type a request first.")
            );
        }

        // QueueComplete with an empty input (the label renders "Submit"): the
        // same inline refusal, click and key alike.
        let mut clicked = app_with("- [x] T1.1: done\n");
        clicked.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut clicked);
        assert_eq!(clicked.primary_label(), "Submit");
        assert_eq!(primary_click(&mut clicked), Action::None);
        let mut keyed = app_with("- [x] T1.1: done\n");
        keyed.project_status = status(true, TaskFileState::Ok, SpecState::Content);
        open_dialog(&mut keyed);
        assert_eq!(keyed.on_key(key(KeyCode::Enter)), Action::None);
        for app in [&mut clicked, &mut keyed] {
            assert!(app.dialog_open());
            assert_eq!(
                app.dialog.status.as_deref(),
                Some("Nothing to submit -- type a request first.")
            );
        }
    }

    #[test]
    fn enter_runs_discovery_and_a_still_opens_the_dialog() {
        // A complete queue: Enter runs a discovery round (T46.1). With pending
        // tasks Enter starts the build loop instead (covered by the
        // key-mapping tests).
        let mut app = app_with("- [x] T1.1: first done\n- [x] T1.2: second done\n");
        assert_eq!(app.on_key(key(KeyCode::Enter)), Action::RunDiscovery);
        assert!(!app.dialog_open());
        assert!(app.status.is_none());
        // The old `s` key no longer opens anything either.
        assert_eq!(app.on_key(key(KeyCode::Char('s'))), Action::None);
        assert!(!app.dialog_open());
        // `a` stays the add-task dialog key.
        assert_eq!(app.on_key(key(KeyCode::Char('a'))), Action::None);
        assert!(app.dialog_open());
        app.on_key(key(KeyCode::Esc));
        assert!(!app.dialog_open());

        // While busy, Enter refuses with the busy messages; each busy
        // case is checked on its own, from an idle app.
        for (apply, reset, message) in [
            (
                EngineEvent::PhaseChanged {
                    phase: Phase::Running,
                },
                EngineEvent::PhaseChanged {
                    phase: Phase::Startup,
                },
                "A build is running; wait for it to finish.",
            ),
            (
                EngineEvent::PlanningChanged { planning: true },
                EngineEvent::PlanningChanged { planning: false },
                "The planner is already running.",
            ),
            (
                EngineEvent::DiscoveryChanged { discovering: true },
                EngineEvent::DiscoveryChanged { discovering: false },
                "A discovery round is running; wait for it to finish.",
            ),
        ] {
            app.apply(apply);
            assert_eq!(app.on_key(key(KeyCode::Enter)), Action::None);
            assert!(
                !app.dialog_open(),
                "Enter while busy must not open the dialog"
            );
            assert_eq!(app.status.as_deref(), Some(message));
            // `a` opens the dialog while busy (T5.3), but only from the
            // focused task list frame (T74.1); the run moved the focus to
            // the agent output frame, so Tab puts it back first. The agent
            // checkbox ignores Tab; Enter is a plain add.
            app.on_key(key(KeyCode::Tab));
            app.on_key(key(KeyCode::Char('a')));
            assert!(app.dialog_open());
            // Opening the dialog keeps the busy refusal message (T20.5).
            assert_eq!(app.status.as_deref(), Some(message));
            for c in "busy add".chars() {
                app.on_key(key(KeyCode::Char(c)));
            }
            app.on_key(key(KeyCode::Tab));
            assert!(!app.dialog.use_agent);
            assert_eq!(
                app.on_key(key(KeyCode::Enter)),
                Action::InjectTask("busy add".into())
            );
            app.on_key(key(KeyCode::Esc));
            assert!(!app.dialog_open());
            app.dialog.editor.clear();
            // Back to idle, so the next case starts from an idle app.
            app.apply(reset);
            assert!(app.is_idle());
        }
    }
}

/// The merged view (T30.1): one screen with the agent output frame stacked above
/// the task list frame, sized by the engine state and the frame focus.
mod view {
    use super::*;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use patok_tui::FrameFocus;
    use ratatui::layout::{Position, Rect};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn wheel(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// 20 done tasks, then 20 pending ones, so the auto-follow offset is positive.
    fn long_tasks() -> String {
        let mut text = String::new();
        for n in 1..=20 {
            text.push_str(&format!("- [x] T9.{n}: done thing {n}\n"));
        }
        for n in 21..=40 {
            text.push_str(&format!("- [ ] T9.{n}: later thing {n}\n"));
        }
        text
    }

    /// 40 pending tasks and none done, so the auto view sits at the top and
    /// only a scroll bar click reaches the rows below it (T19.1).
    fn pending_tasks() -> String {
        let mut text = String::new();
        for n in 1..=40 {
            text.push_str(&format!("- [ ] T9.{n}: pending thing {n}\n"));
        }
        text
    }

    /// An app with the long queue and 30 lines of agent output, so both frames
    /// have something to scroll.
    fn long_app() -> App {
        let mut app = app_with(&long_tasks());
        for n in 1..=30 {
            app.apply(agent(AgentEvent::Text {
                text: format!("output line {n}"),
            }));
        }
        app
    }

    fn app_with(tasks: &str) -> App {
        App::new(snapshot(tasks).build(), "0.1.0".into())
    }

    #[test]
    fn idle_defaults_to_the_task_list_frame() {
        let app = long_app();
        assert_eq!(app.focus, FrameFocus::Tasks);
        draw(&app, 80, 24);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        // The rail line takes the top row; the unfocused output frame shrinks
        // to 5 content lines plus its border below it.
        assert_eq!((output.y, output.height), (1, 7));
        // The focused task list takes the rest, stacked below the output frame.
        assert_eq!((tasks.y, tasks.height), (8, 15));
        assert_eq!(tasks.x, output.x);
        assert_eq!(output.x, 0);
    }

    #[test]
    fn a_running_build_defaults_to_the_output_frame() {
        let mut app = long_app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        assert_eq!(app.focus, FrameFocus::Output);
        draw(&app, 80, 24);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        assert_eq!((output.y, output.height), (1, 15));
        assert_eq!((tasks.y, tasks.height), (16, 7));
        // The horizontal rail costs the frames no columns.
        assert_eq!((output.x, tasks.x), (0, 0));
        assert_eq!((output.width, tasks.width), (80, 80));
    }

    #[test]
    fn planner_and_discovery_runs_default_to_the_output_frame() {
        let mut app = long_app();
        app.apply(EngineEvent::PlanningChanged { planning: true });
        assert_eq!(app.focus, FrameFocus::Output);
        app.apply(EngineEvent::PlanningChanged { planning: false });
        assert_eq!(app.focus, FrameFocus::Tasks);
        app.apply(EngineEvent::DiscoveryChanged { discovering: true });
        assert_eq!(app.focus, FrameFocus::Output);
        app.apply(EngineEvent::DiscoveryChanged { discovering: false });
        assert_eq!(app.focus, FrameFocus::Tasks);
    }

    #[test]
    fn the_split_is_never_equal_halves() {
        use patok_tui::frame_constraints;
        use ratatui::layout::Constraint;
        assert_eq!(
            frame_constraints(FrameFocus::Output, 22),
            [Constraint::Min(1), Constraint::Length(7)]
        );
        assert_eq!(
            frame_constraints(FrameFocus::Tasks, 22),
            [Constraint::Length(7), Constraint::Min(1)]
        );
    }

    /// The unfocused frame keeps its 5 content lines while the focused one
    /// still gets 10 or more; with less room it collapses to a single line.
    #[test]
    fn the_unfocused_frame_collapses_to_a_line_when_the_focused_one_gets_under_ten_lines() {
        use patok_tui::{collapses_to_line, frame_constraints};
        use ratatui::layout::Constraint;
        // 19 rows: shrunk 7 beside a focused 12 (10 content lines) -- still shrunk.
        assert!(!collapses_to_line(19));
        // 18 rows: the focused frame would get 9 content lines -- collapse.
        assert!(collapses_to_line(18));
        assert_eq!(
            frame_constraints(FrameFocus::Output, 18),
            [Constraint::Min(1), Constraint::Length(1)]
        );
        assert_eq!(
            frame_constraints(FrameFocus::Tasks, 18),
            [Constraint::Length(1), Constraint::Min(1)]
        );
        assert_eq!(
            frame_constraints(FrameFocus::Output, 19),
            [Constraint::Min(1), Constraint::Length(7)]
        );
    }

    /// A 20-row terminal leaves the frames 18 rows: the unfocused one is one
    /// line, the focused one takes the other 17, in both focus states.
    #[test]
    fn a_short_terminal_collapses_the_unfocused_frame() {
        let mut app = long_app();
        draw(&app, 80, 20);
        assert_eq!(app.focus, FrameFocus::Tasks);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        assert_eq!((output.y, output.height), (1, 1));
        assert_eq!((tasks.y, tasks.height), (2, 17));
        app.on_key(key(KeyCode::Tab));
        draw(&app, 80, 20);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        assert_eq!((output.y, output.height), (1, 17));
        assert_eq!((tasks.y, tasks.height), (18, 1));
    }

    /// The collapsed output frame is one rule line with the agent title, the
    /// timer and the `[ ↓ ]` button; the collapsed task list carries the
    /// current task's id and `[ ↑ ]`.
    #[test]
    fn collapsed_frames_are_one_line_with_their_button() {
        let mut app = long_app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app.apply(EngineEvent::TaskStarted {
            id: "T9.21".into(),
            description: "later thing 21".into(),
        });
        // Running focuses the output frame: the task list collapses.
        let screen = draw(&app, 60, 16);
        let line = screen
            .lines()
            .nth(app.layout.tasks_area.get().y as usize)
            .unwrap();
        assert!(
            line.starts_with("─ Tasks | 20/40 - 20 left | T9.21 "),
            "{line:?}"
        );
        assert!(line.ends_with("─ [ ↑ ] ─"), "{line:?}");
        assert_eq!(line.chars().count(), 60);
        assert!(!line.contains('┌') && !line.contains('│'), "{line:?}");

        app.on_key(key(KeyCode::Tab));
        let screen = draw(&app, 60, 16);
        let line = screen
            .lines()
            .nth(app.layout.output_area.get().y as usize)
            .unwrap();
        assert!(line.starts_with("─ "), "{line:?}");
        assert!(line.ends_with("─ [ ↓ ] ─"), "{line:?}");
        assert_eq!(line.chars().count(), 60);
        // The expanded task list keeps its border and drops the task id.
        assert!(screen.contains("┌ Tasks | 20/40 - 20 left"), "{screen}");
        assert!(!screen.contains("T9.21 ─"), "{screen}");
    }

    /// Without a current task the collapsed title carries just the counts, and
    /// a title too long for the line gives up the id first.
    #[test]
    fn the_collapsed_task_title_gives_up_the_id_first() {
        let mut app = long_app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        let screen = draw(&app, 60, 16);
        let line = screen
            .lines()
            .nth(app.layout.tasks_area.get().y as usize)
            .unwrap();
        assert!(line.starts_with("─ Tasks | 20/40 - 20 left ─"), "{line:?}");
        app.apply(EngineEvent::TaskStarted {
            id: "T9.21".into(),
            description: "later thing 21".into(),
        });
        let screen = draw(&app, 36, 16);
        let line = screen
            .lines()
            .nth(app.layout.tasks_area.get().y as usize)
            .unwrap();
        assert!(line.starts_with("─ Tasks | 20/40 - 20 left "), "{line:?}");
        assert!(!line.contains("T9.21"), "{line:?}");
    }

    /// A click on a collapsed frame gives it the focus, so the layout swaps.
    #[test]
    fn clicking_a_collapsed_frame_expands_it() {
        let mut app = long_app();
        draw(&app, 80, 20);
        assert_eq!(app.focus, FrameFocus::Tasks);
        let output = app.layout.output_area.get();
        app.on_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            output.x + 3,
            output.y,
        ));
        draw(&app, 80, 20);
        assert_eq!(app.focus, FrameFocus::Output);
        assert_eq!(app.layout.output_area.get().height, 17);
        assert_eq!(app.layout.tasks_area.get().height, 1);
    }

    #[test]
    fn tab_switches_the_focus_and_resizes_the_frames() {
        let mut app = long_app();
        draw(&app, 80, 24);
        assert_eq!(app.focus, FrameFocus::Tasks);
        app.on_key(key(KeyCode::Tab));
        draw(&app, 80, 24);
        assert_eq!(app.focus, FrameFocus::Output);
        // The rail line costs the body one row, so the focused output frame
        // takes what is left above the fixed task list frame.
        assert_eq!(
            (
                app.layout.output_area.get().height,
                app.layout.tasks_area.get().height
            ),
            (15, 7)
        );
        app.on_key(key(KeyCode::Tab));
        draw(&app, 80, 24);
        assert_eq!(app.focus, FrameFocus::Tasks);
        assert_eq!(
            (
                app.layout.output_area.get().height,
                app.layout.tasks_area.get().height
            ),
            (7, 15)
        );
    }

    #[test]
    fn a_mouse_click_focuses_the_frame_it_lands_in() {
        let mut app = long_app();
        draw(&app, 80, 24);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        assert_eq!(app.focus, FrameFocus::Tasks);
        app.on_mouse(click(output.x + 1, output.y + 2));
        assert_eq!(app.focus, FrameFocus::Output);
        app.on_mouse(click(tasks.x + 2, tasks.y + 3));
        assert_eq!(app.focus, FrameFocus::Tasks);
        // Clicks on the rail or the status line change nothing.
        app.on_mouse(click(0, 0));
        assert_eq!(app.focus, FrameFocus::Tasks);
        app.on_mouse(click(0, 23));
        assert_eq!(app.focus, FrameFocus::Tasks);
        // Other buttons and other mouse events change nothing.
        app.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            ..click(output.x + 1, output.y + 2)
        });
        assert_eq!(app.focus, FrameFocus::Tasks);
        // An open modal swallows every click.
        app.on_key(key(KeyCode::Char('a')));
        assert!(app.dialog_open());
        app.on_mouse(click(output.x + 1, output.y + 1));
        assert_eq!(app.focus, FrameFocus::Tasks);
    }

    #[test]
    fn up_down_move_the_task_cursor_or_scroll_the_output() {
        let mut app = long_app();
        draw(&app, 80, 24);
        // Idle: the task list is focused, so Up and Down move only its cursor.
        // Until the first press the selection sits on the first pending task.
        assert_eq!(app.selected_task_index(), Some(20));
        assert!(draw(&app, 80, 24).contains("T9.17"));
        app.on_key(key(KeyCode::Up));
        app.on_key(key(KeyCode::Char('k')));
        assert_eq!(app.selected_task_index(), Some(18));
        assert_eq!((app.task_scroll, app.scroll), (0, 0));
        assert!(draw(&app, 80, 24).contains("T9.17"));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Char('j')));
        assert_eq!(app.selected_task_index(), Some(20));

        // Busy: the output frame is focused; Up and Down move only the output scroll.
        let cursor = app.task_cursor;
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        draw(&app, 80, 24);
        assert!(app.layout.max_scroll.get() > 0);
        app.on_key(key(KeyCode::Up));
        assert_eq!(
            (app.scroll, app.task_scroll, app.task_cursor),
            (1, 0, cursor)
        );
        app.on_key(key(KeyCode::Down));
        assert_eq!(app.scroll, 0);

        // Tab moves the keys back to the task list, leaving the output scroll alone.
        app.on_key(key(KeyCode::Tab));
        draw(&app, 80, 24);
        app.on_key(key(KeyCode::Up));
        assert_eq!(app.selected_task_index(), Some(19));
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn j_k_move_the_task_cursor_and_the_view_follows() {
        let mut app = long_app();
        draw(&app, 80, 24);
        for _ in 0..15 {
            app.on_key(key(KeyCode::Down));
        }
        assert_eq!(app.selected_task_index(), Some(35));
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("T9.36"));
        assert!(screen.contains("T9.25"));
        assert!(!screen.contains("T9.24 "));
        insta::assert_snapshot!(screen);

        for _ in 0..40 {
            app.on_key(key(KeyCode::Up));
        }
        assert_eq!(app.selected_task_index(), Some(0));
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("T9.1 "));
        insta::assert_snapshot!(screen);

        for _ in 0..100 {
            app.on_key(key(KeyCode::Char('j')));
        }
        assert_eq!(app.selected_task_index(), Some(39));
        assert!(draw(&app, 80, 24).contains("T9.40"));

        // Shifted letters are not the cursor's keys.
        app.on_key(KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT));
        app.on_key(KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT));
        assert_eq!(app.selected_task_index(), Some(39));
    }

    #[test]
    fn task_edit_keys_act_on_the_selected_task_and_refuse_done_rows() {
        use patok_tui::{Action, TaskChange};
        let mut app = long_app();
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT)),
            Action::ChangeTask {
                id: "T9.21".into(),
                change: TaskChange::MoveUp
            }
        );

        app.task_cursor = Some(0);
        assert_eq!(app.on_key(key(KeyCode::Char('K'))), Action::None);
        assert!(app.status.as_deref().unwrap().contains("completed"));

        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.on_key(key(KeyCode::Char('d'))), Action::Detach);
    }

    #[test]
    fn the_edit_key_opens_a_prefilled_dialog_and_refuses_done_rows() {
        use patok_tui::Action;
        let mut app = long_app();
        app.on_key(key(KeyCode::Char('e')));
        assert!(app.dialog_open());
        app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        for c in "Rename".chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(
            app.on_key(key(KeyCode::Enter)),
            Action::EditTask {
                id: "T9.21".into(),
                description: "Rename".into()
            }
        );
        app.on_key(key(KeyCode::Esc));
        assert!(!app.dialog_open());

        app.task_cursor = Some(0);
        assert_eq!(app.on_key(key(KeyCode::Char('e'))), Action::None);
        assert!(app.status.as_deref().unwrap().contains("completed"));
    }

    #[test]
    fn the_selected_row_is_highlighted_only_in_the_focused_tasks_frame() {
        use ratatui::style::Modifier;
        let mut app = long_app();
        let row_style = |app: &App, id: &str| {
            let buffer = draw_buffer(app);
            for y in 0..buffer.area.height {
                let text: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect();
                if let Some(at) = text.find(id) {
                    let x = text[..at].chars().count() as u16;
                    return buffer[(x, y)].style();
                }
            }
            panic!("{id} not on screen");
        };
        let highlighted = Some(app.theme().highlighted_text);
        let style = row_style(&app, "T9.21");
        assert_eq!(style.fg, highlighted);
        assert!(style.add_modifier.contains(Modifier::BOLD));
        assert_ne!(row_style(&app, "T9.22").fg, highlighted);

        app.on_key(key(KeyCode::Tab));
        assert_ne!(row_style(&app, "T9.21").fg, highlighted);
    }

    #[test]
    fn a_wheel_step_scrolls_past_the_cursor_and_the_next_key_snaps_back() {
        let mut app = long_app();
        draw(&app, 80, 24);
        for _ in 0..15 {
            app.on_key(key(KeyCode::Down));
        }
        draw(&app, 80, 24);
        let tasks = app.layout.tasks_area.get();
        for _ in 0..3 {
            app.on_mouse(wheel(MouseEventKind::ScrollUp, tasks.x + 2, tasks.y + 3));
        }
        assert_eq!(app.task_scroll, 3);
        assert_eq!(app.selected_task_index(), Some(35));
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("T9.22"));
        assert!(!screen.contains("T9.21 "));
        insta::assert_snapshot!(screen);

        app.on_key(key(KeyCode::Char('j')));
        assert_eq!(app.task_scroll, 0);
        assert_eq!(app.selected_task_index(), Some(36));
        assert!(draw(&app, 80, 24).contains("T9.37"));

        for _ in 0..100 {
            app.on_mouse(wheel(MouseEventKind::ScrollUp, tasks.x + 2, tasks.y + 3));
        }
        assert_eq!(app.task_scroll, app.layout.task_max_scroll.get());
        for _ in 0..100 {
            app.on_mouse(wheel(MouseEventKind::ScrollDown, tasks.x + 2, tasks.y + 3));
        }
        assert_eq!(app.task_scroll, 0);
    }

    #[test]
    fn a_replaced_task_list_clamps_the_cursor() {
        let mut app = long_app();
        draw(&app, 80, 24);
        for _ in 0..100 {
            app.on_key(key(KeyCode::Down));
        }
        assert_eq!(app.selected_task_index(), Some(39));
        app.apply(EngineEvent::TasksChanged {
            tasks: patok_core::task::parse("- [ ] T1.1: a\n- [ ] T1.2: b\n- [ ] T1.3: c\n"),
        });
        assert_eq!(app.selected_task_index(), Some(2));
        draw(&app, 80, 24);

        app.apply(EngineEvent::TasksChanged { tasks: Vec::new() });
        assert_eq!(app.task_cursor, None);
        assert_eq!(app.selected_task_index(), None);
        assert!(draw(&app, 80, 24).contains("no tasks in TASKS.md"));
    }

    #[test]
    fn the_hit_test_maps_the_pointer_to_the_frame_it_is_over() {
        use patok_tui::frame_at;
        use ratatui::layout::{Position, Rect};
        // The real idle layout at 80x24 (T53.1, T86.1): the rail's fixed
        // column on the left, the output frame at rows 0-6 beside it, the
        // task list frame at rows 7-22, the status line below.
        let output = Rect::new(6, 0, 74, 7);
        let tasks = Rect::new(6, 7, 74, 16);
        let at = |column, row| frame_at(Position::new(column, row), output, tasks);
        // Inside the output frame: the top-left corner, the middle, the bottom row.
        assert_eq!(at(6, 0), Some(FrameFocus::Output));
        assert_eq!(at(10, 3), Some(FrameFocus::Output));
        assert_eq!(at(6, 6), Some(FrameFocus::Output));
        // Inside the task list frame: the shared boundary row below the output
        // frame belongs to it alone, so do the middle and the bottom-right corner.
        assert_eq!(at(6, 7), Some(FrameFocus::Tasks));
        assert_eq!(at(10, 15), Some(FrameFocus::Tasks));
        assert_eq!(at(79, 22), Some(FrameFocus::Tasks));
        // Outside both frames: the rail's column, the status line, and a
        // column past the frames' right edge.
        assert_eq!(at(0, 0), None);
        assert_eq!(at(0, 23), None);
        assert_eq!(at(2, 5), None);
        assert_eq!(at(80, 5), None);
    }

    #[test]
    fn a_wheel_step_scrolls_only_the_frame_the_pointer_is_over() {
        let mut app = long_app();
        draw(&app, 80, 24);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        assert_eq!(app.focus, FrameFocus::Tasks);
        assert!(app.layout.task_max_scroll.get() > 0);
        assert!(app.layout.max_scroll.get() > 0);

        // A wheel step over the task list scrolls only the task list.
        app.on_mouse(wheel(MouseEventKind::ScrollUp, tasks.x + 2, tasks.y + 3));
        assert_eq!((app.task_scroll, app.scroll), (1, 0));
        assert_eq!(app.focus, FrameFocus::Tasks);

        // A wheel step over the agent output scrolls only the output, even
        // though the task list holds the focus, and the focus stays put.
        app.on_mouse(wheel(MouseEventKind::ScrollUp, output.x + 1, output.y + 2));
        assert_eq!((app.task_scroll, app.scroll), (1, 1));
        assert_eq!(app.focus, FrameFocus::Tasks);

        // Wheel events on the rail and the status line change nothing.
        app.on_mouse(wheel(MouseEventKind::ScrollUp, 0, 0));
        app.on_mouse(wheel(MouseEventKind::ScrollDown, 0, 23));
        assert_eq!((app.task_scroll, app.scroll), (1, 1));

        // ScrollDown walks both offsets back to their auto-follow view.
        app.on_mouse(wheel(MouseEventKind::ScrollDown, tasks.x + 1, tasks.y + 1));
        assert_eq!((app.task_scroll, app.scroll), (0, 1));
        app.on_mouse(wheel(
            MouseEventKind::ScrollDown,
            output.x + 1,
            output.y + 1,
        ));
        assert_eq!((app.task_scroll, app.scroll), (0, 0));

        // Clamping: many steps up over the task list stop at its top, and many
        // steps down stop at the auto-follow view.
        for _ in 0..100 {
            app.on_mouse(wheel(MouseEventKind::ScrollUp, tasks.x + 2, tasks.y + 3));
        }
        assert_eq!(app.task_scroll, app.layout.task_max_scroll.get());
        for _ in 0..100 {
            app.on_mouse(wheel(MouseEventKind::ScrollDown, tasks.x + 2, tasks.y + 3));
        }
        assert_eq!(app.task_scroll, 0);
        // The same clamp on the output frame: up stops at its top (the oldest
        // line), down resumes the live bottom.
        for _ in 0..100 {
            app.on_mouse(wheel(MouseEventKind::ScrollUp, output.x + 1, output.y + 2));
        }
        assert_eq!(app.scroll, app.layout.max_scroll.get());
        for _ in 0..100 {
            app.on_mouse(wheel(
                MouseEventKind::ScrollDown,
                output.x + 1,
                output.y + 2,
            ));
        }
        assert_eq!(app.scroll, 0);

        // Auto-follow pause, exactly like the Up key: a wheel step over the
        // output holds the view while new output streams in, and a step back
        // down resumes the live bottom.
        assert!(draw(&app, 80, 24).contains("output line 30"));
        app.on_mouse(wheel(MouseEventKind::ScrollUp, output.x + 1, output.y + 2));
        assert_eq!(app.scroll, 1);
        app.apply(agent(AgentEvent::Text {
            text: "output line 31".into(),
        }));
        let screen = draw(&app, 80, 24);
        assert!(screen.contains("output line 30"));
        assert!(!screen.contains("output line 31"));
        app.on_mouse(wheel(
            MouseEventKind::ScrollDown,
            output.x + 1,
            output.y + 2,
        ));
        assert_eq!(app.scroll, 0);
        assert!(draw(&app, 80, 24).contains("output line 31"));

        // The focus never moved through any of it, and a click still moves it.
        assert_eq!(app.focus, FrameFocus::Tasks);
        app.on_mouse(click(output.x + 1, output.y + 2));
        assert_eq!(app.focus, FrameFocus::Output);
    }

    #[test]
    fn wheel_scrolled_frames_render_their_scrolled_content() {
        let mut app = long_app();
        draw(&app, 80, 24);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        // Two wheel steps over the task list move it up two rows while the
        // output frame sits at its live bottom.
        app.on_mouse(wheel(MouseEventKind::ScrollUp, tasks.x + 2, tasks.y + 3));
        app.on_mouse(wheel(MouseEventKind::ScrollUp, tasks.x + 2, tasks.y + 3));
        assert_eq!((app.task_scroll, app.scroll), (2, 0));
        let tasks_scrolled = draw(&app, 80, 24);
        assert!(tasks_scrolled.contains("T9.15"));
        insta::assert_snapshot!(tasks_scrolled);
        // The reverse: two wheel steps over the output hold its view two lines
        // above the live bottom while the task list stays at its auto view.
        app.on_mouse(wheel(MouseEventKind::ScrollUp, output.x + 1, output.y + 2));
        app.on_mouse(wheel(MouseEventKind::ScrollUp, output.x + 1, output.y + 2));
        assert_eq!((app.task_scroll, app.scroll), (2, 2));
        let output_scrolled = draw(&app, 80, 24);
        assert!(output_scrolled.contains("output line 28"));
        insta::assert_snapshot!(output_scrolled);
    }

    #[test]
    fn one_header_two_frames_and_no_explore_strip() {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app.apply(EngineEvent::TaskStarted {
            id: "T1.2".into(),
            description: "add the parser for task files".into(),
        });
        app.apply(agent(AgentEvent::Text {
            text: "working on it".into(),
        }));
        let screen = draw(&app, 80, 24);
        let lines: Vec<&str> = screen.lines().collect();
        // The status and the run mode lead the rail line above the frames;
        // the bottom line holds only the key buttons.
        assert!(
            lines[0].starts_with("─ Running ─ sprint ─── [ R ]"),
            "{screen}"
        );
        assert!(
            lines[23].trim_start().starts_with("[ Esc ] stop"),
            "{screen}"
        );
        assert!(lines[1].starts_with("┌ Builder"), "{screen}");
        let tasks = app.layout.tasks_area.get();
        assert!(lines[usize::from(tasks.y)].contains("┌ Tasks | 1/3 - 2 left"));
        assert!(screen.contains("working on it"));
        assert!(screen.contains("T1.2"));
        // No explore strip content anywhere.
        assert!(!screen.contains("Work is ready to continue."));
        assert!(!screen.contains("SPEC.md"));
        insta::assert_snapshot!(screen);
    }

    /// The scroll bars of T19.1 sit on the frame border's own column, one
    /// column wide, with a `┃` thumb on a `│` track; at the live bottom the
    /// output thumb reaches the track's last row.
    #[test]
    fn overflowing_frames_draw_a_bar_on_the_right_border_column() {
        let app = long_app();
        draw(&app, 80, 24);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        let output_bar = app.layout.output_bar.get();
        let task_bar = app.layout.task_bar.get();
        assert_eq!(output_bar.x, output.right() - 1);
        assert_eq!(task_bar.x, tasks.right() - 1);
        assert_eq!(output_bar.width, 1);
        assert_eq!(task_bar.width, 1);
        let buffer = draw_buffer(&app);
        let track = |bar: Rect| {
            (bar.y..bar.bottom())
                .map(|y| buffer[(bar.x, y)].symbol())
                .collect::<String>()
        };
        assert!(track(output_bar).contains('┃'), "the output thumb");
        assert!(track(task_bar).contains('┃'), "the task list thumb");
        assert!(track(output_bar).contains('│'), "the output rail");
        assert!(track(task_bar).contains('│'), "the task list rail");
        // The live bottom pins the output thumb to the track's bottom row.
        assert_eq!(
            buffer[(output_bar.x, output_bar.bottom() - 1)].symbol(),
            "┃"
        );
    }

    /// Content that fits draws no bar: both rects are zero and the frames'
    /// right border columns stay the plain `│` (T19.1).
    #[test]
    fn frames_whose_content_fits_show_no_bar() {
        let app = app();
        let screen = draw(&app, 80, 24);
        assert_eq!(app.layout.output_bar.get(), Rect::default());
        assert_eq!(app.layout.task_bar.get(), Rect::default());
        assert!(!screen.contains('┃'), "{screen}");
        let buffer = draw_buffer(&app);
        for area in [app.layout.output_area.get(), app.layout.tasks_area.get()] {
            for y in area.y + 1..area.bottom() - 1 {
                assert_eq!(buffer[(area.right() - 1, y)].symbol(), "│");
            }
        }
    }

    /// On a short terminal the unfocused frame collapses to a single line and
    /// shows no bar, whichever frame holds the focus (T19.1).
    #[test]
    fn a_collapsed_frame_shows_no_bar() {
        for focus in [FrameFocus::Tasks, FrameFocus::Output] {
            let mut app = long_app();
            app.focus = focus;
            draw(&app, 80, 20);
            let (area, bar) = if focus == FrameFocus::Tasks {
                (app.layout.output_area.get(), app.layout.output_bar.get())
            } else {
                (app.layout.tasks_area.get(), app.layout.task_bar.get())
            };
            assert_eq!(area.height, 1, "{focus:?} collapses to one line");
            assert_eq!(bar, Rect::default(), "{focus:?} collapsed bar rect");
            let buffer = draw_buffer_of(&app, 80, 20);
            let line: String = (0..80).map(|x| buffer[(x, area.y)].symbol()).collect();
            assert!(!line.contains('┃'), "{focus:?} collapsed line: {line}");
        }
    }

    /// With the output focused and agent tabs present, the bar's track covers
    /// the content rows only: the tab row and the focused frame's hints row
    /// keep the plain border (T19.1).
    #[test]
    fn the_output_bar_excludes_the_tab_row_and_the_hints_row() {
        let one = AgentSlot::Agent(1);
        let two = AgentSlot::Agent(2);
        let mut app = app();
        app.apply(EngineEvent::DiscoveryChanged { discovering: true });
        app.apply(started("claude", Some("claude-sonnet-5-5"), one));
        app.apply(started("vibe", None, two));
        let selected = app.run.tabs.as_ref().unwrap().selected;
        for n in 1..=30 {
            app.apply(EngineEvent::Agent {
                event: AgentEvent::Text {
                    text: format!("tab line {n}"),
                },
                slot: Some(selected),
            });
        }
        assert_eq!(app.focus, FrameFocus::Output);
        draw(&app, 80, 24);
        let output = app.layout.output_area.get();
        let bar = app.layout.output_bar.get();
        assert_eq!(bar.x, output.right() - 1);
        // Below the top border and the tab row...
        assert_eq!(bar.y, output.y + 2);
        // ...and above the hints row and the bottom border.
        assert_eq!(bar.bottom(), output.bottom() - 2);
        assert!(!bar.contains(Position::new(bar.x, output.y + 1)));
        assert!(!bar.contains(Position::new(bar.x, output.bottom() - 2)));
        let buffer = draw_buffer(&app);
        assert_eq!(buffer[(bar.x, output.y + 1)].symbol(), "│", "the tab row");
        assert_eq!(
            buffer[(bar.x, output.bottom() - 2)].symbol(),
            "│",
            "the hints row"
        );
        assert!(
            (bar.y..bar.bottom()).any(|y| buffer[(bar.x, y)].symbol() == "┃"),
            "the overflowing pane still shows its thumb"
        );
    }

    /// A click on the output bar jumps proportionally -- the top row to the
    /// oldest line, the bottom row to the live bottom -- without moving the
    /// focus (T19.1).
    #[test]
    fn a_click_on_the_output_bar_jumps_without_moving_the_focus() {
        let mut app = long_app();
        draw(&app, 80, 24);
        let bar = app.layout.output_bar.get();
        let max_scroll = app.layout.max_scroll.get();
        assert!(max_scroll > 0);
        assert!(bar.height > 1);
        assert_eq!(app.focus, FrameFocus::Tasks);
        app.on_mouse(click(bar.x, bar.y));
        assert_eq!(
            app.scroll, max_scroll,
            "the top row reaches the oldest line"
        );
        assert_eq!(app.focus, FrameFocus::Tasks);
        app.on_mouse(click(bar.x, bar.bottom() - 1));
        assert_eq!(app.scroll, 0, "the bottom row reaches the live bottom");
        assert_eq!(app.focus, FrameFocus::Tasks);
    }

    /// On a fresh all-pending queue longer than the frame the follow view is
    /// the top, so only the bar reaches the rows below it (T19.1): a
    /// bottom-row click shows the last task, the wheel moves one row from
    /// there, a row click keeps the same rows on screen without
    /// underflowing, and a cursor key resets the below-follow scroll.
    #[test]
    fn the_task_list_bar_scrolls_below_the_follow_view() {
        let mut app = app_with(&pending_tasks());
        draw(&app, 80, 24);
        assert_eq!(app.layout.task_follow.get(), 0);
        let bar = app.layout.task_bar.get();
        assert!(bar.height > 1);
        let rows = app.layout.task_rows.get();
        let last_offset = 40 - usize::from(rows.height);

        // A bottom-row click jumps past the follow view to the last task.
        app.on_mouse(click(bar.x, bar.bottom() - 1));
        assert_eq!(app.task_scroll, 0);
        assert_eq!(app.task_below, app.layout.task_below_max.get());
        draw(&app, 80, 24);
        assert_eq!(app.layout.task_offset.get(), last_offset);
        assert!(draw(&app, 80, 24).contains("T9.40"));

        // A wheel step up from there moves exactly one row.
        app.on_mouse(wheel(MouseEventKind::ScrollUp, bar.x, bar.y));
        draw(&app, 80, 24);
        assert_eq!(app.layout.task_offset.get(), last_offset - 1);

        // A row click keeps the same rows on screen and never underflows.
        let rows = app.layout.task_rows.get();
        let offset = app.layout.task_offset.get();
        app.on_mouse(click(rows.x + 2, rows.y + 1));
        draw(&app, 80, 24);
        assert_eq!(app.layout.task_offset.get(), offset);

        // A cursor key resets the below-follow scroll.
        app.on_mouse(click(bar.x, bar.bottom() - 1));
        assert!(app.task_below > 0);
        app.on_key(key(KeyCode::Down));
        assert_eq!(app.task_below, 0);
    }

    /// A click on the right border of a frame whose content fits -- no bar
    /// drawn -- still focuses the frame like any border click (T19.1).
    #[test]
    fn a_border_click_without_a_bar_still_focuses_the_frame() {
        let mut app = app();
        draw(&app, 80, 24);
        assert_eq!(app.layout.output_bar.get(), Rect::default());
        assert_eq!(app.layout.task_bar.get(), Rect::default());
        assert_eq!(app.focus, FrameFocus::Tasks);
        let output = app.layout.output_area.get();
        app.on_mouse(click(output.right() - 1, output.y + 2));
        assert_eq!(app.focus, FrameFocus::Output);
    }
}

/// The focused dashboard frame's key hints strip (T71.1): the frame that owns
/// the keyboard reserves the bottom row inside its borders for a one-line
/// list of its keys -- every label matching what `App::on_key` does with the
/// key -- rendered in the theme's low-emphasis footer colour so it recolours
/// with the active theme. The unfocused frame has no strip at all, so exactly
/// one strip shows at any time, Tab swaps it between the two frames without
/// triggering any pane action, and a narrow frame sheds its trailing hints
/// without ever touching the borders.
mod hints {
    use super::*;
    use crossterm::event::{KeyEvent, KeyModifiers};
    use patok_config::Theme as ThemeKey;
    use patok_tui::{Action, FrameFocus, Modal, TaskChange, Theme, fitted_hints};
    use ratatui::layout::Rect;

    const W: u16 = 80;
    const H: u16 = 24;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn buffer(app: &App) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
        terminal.draw(|frame| render(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// The bottom row inside one frame's borders: the row the hints strip
    /// occupies when that frame is focused.
    fn bottom_row(area: Rect) -> Rect {
        Rect::new(area.x + 1, area.y + area.height - 2, area.width - 2, 1)
    }

    /// One row's text between the frame's borders.
    fn row_text(buffer: &ratatui::buffer::Buffer, row: Rect) -> String {
        (row.x..row.x + row.width)
            .map(|x| buffer[(x, row.y)].symbol())
            .collect()
    }

    /// Asserts `text` is rendered on `row` in the theme's footer colour, cell
    /// by cell, so the strip is pinned by its style and not just its text.
    fn assert_strip(
        buffer: &ratatui::buffer::Buffer,
        row: Rect,
        text: &str,
        colour: ratatui::style::Color,
    ) {
        let rendered = row_text(buffer, row);
        assert_eq!(rendered.trim_end(), text, "on row y={}", row.y);
        for (i, ch) in text.chars().enumerate() {
            let cell = &buffer[(row.x + i as u16, row.y)];
            assert_eq!(cell.symbol(), ch.to_string());
            assert_eq!(
                cell.style().fg,
                Some(colour),
                "hint cell {i} wears the footer colour"
            );
        }
    }

    fn running() -> App {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app
    }

    fn themed(mut app: App, theme: ThemeKey) -> App {
        app.tui.theme = theme;
        app.tui.truecolor = Some(true);
        app
    }

    /// The idle task list strip with every hint that fits the 80-column
    /// frame (T75.1 dropped the idle `q quit` entry; T4.4 shortened the labels
    /// and added the edit, delete, select and move hints; T18.1 added the
    /// reader's Space hint, which pushes the trailing `Tab output` off the
    /// strip at this width).
    const TASKS_STRIP: &str =
        " a add · e edit · Space read · d delete · Enter start · ↑↓ select · HJKL move";
    /// The focused output frame's strip with every hint that fits the
    /// 80-column frame (T124.1 dropped the leading `v rail view` entry,
    /// which makes the trailing `Tab tasks` hint fit; T125.1 removed the
    /// `v` binding itself).
    const OUTPUT_STRIP: &str = " ↑↓ scroll · PgUp/PgDn page · End follow · Tab tasks";

    #[test]
    fn the_focused_task_list_shows_its_hints_along_its_bottom_edge() {
        let app = app();
        assert_eq!(app.focus, FrameFocus::Tasks);
        let buffer = buffer(&app);
        let theme = Theme::DARK;
        assert_strip(
            &buffer,
            bottom_row(app.layout.tasks_area.get()),
            TASKS_STRIP,
            theme.muted_text,
        );
        // The idle task list strip no longer advertises the quit key (T75.1)
        // -- pressing `q` still quits, the hint line just does not say so.
        let rendered = row_text(&buffer, bottom_row(app.layout.tasks_area.get()));
        assert!(!rendered.contains('q'), "the tasks strip lists no q hint");
        assert!(
            !rendered.contains("quit"),
            "the tasks strip lists no quit label"
        );
        // The tasks strip advertises the task edit keys (T4.4) and the
        // reader's key (T18.1)...
        for hint in ["e edit", "Space read", "d delete", "HJKL move"] {
            assert!(rendered.contains(hint), "the tasks strip lists {hint}");
        }
        // ...and the removed inject key (T5.4) is advertised nowhere.
        assert!(
            !rendered.contains("inject"),
            "the tasks strip lists no inject hint"
        );
        assert_eq!(
            OUTPUT_STRIP,
            " ↑↓ scroll · PgUp/PgDn page · End follow · Tab tasks"
        );
        // The unfocused output frame has no strip, so exactly one of the two
        // frames shows hints at any time.
        let output_row = bottom_row(app.layout.output_area.get());
        assert!(row_text(&buffer, output_row).trim().is_empty());
        // The strip stays clear of the frame's borders.
        let tasks = app.layout.tasks_area.get();
        let row = bottom_row(tasks);
        assert_eq!(buffer[(tasks.x, row.y)].symbol(), "│");
        assert_eq!(buffer[(tasks.right() - 1, row.y)].symbol(), "│");
    }

    #[test]
    fn the_focused_output_frame_shows_its_hints_along_its_bottom_edge() {
        let app = running();
        assert_eq!(app.focus, FrameFocus::Output);
        let buffer = buffer(&app);
        let theme = Theme::DARK;
        assert_strip(
            &buffer,
            bottom_row(app.layout.output_area.get()),
            OUTPUT_STRIP,
            theme.muted_text,
        );
        // The unfocused task list frame has no strip.
        let tasks_row = bottom_row(app.layout.tasks_area.get());
        assert!(row_text(&buffer, tasks_row).trim().is_empty());
    }

    #[test]
    fn the_strip_recolours_with_the_active_theme() {
        let app = themed(app(), ThemeKey::TokyoNightDark);
        let theme = Theme::resolve(ThemeKey::TokyoNightDark, Some(true));
        let buffer = buffer(&app);
        assert_strip(
            &buffer,
            bottom_row(app.layout.tasks_area.get()),
            TASKS_STRIP,
            theme.muted_text,
        );
        // The palette theme's footer colour differs from the default one, so
        // the strip really follows the theme and no literal is baked in.
        assert_ne!(theme.muted_text, Theme::DARK.muted_text);
    }

    #[test]
    fn tab_swaps_the_strip_between_the_frames_without_any_pane_action() {
        let mut app = app();
        buffer(&app);
        let (scroll, task_scroll) = (app.scroll, app.task_scroll);
        let (max_scroll, task_max_scroll) = (
            app.layout.max_scroll.get(),
            app.layout.task_max_scroll.get(),
        );
        assert_eq!(app.on_key(key(KeyCode::Tab)), Action::None);
        assert_eq!(app.focus, FrameFocus::Output);
        // The toggle is not a pane action: no scroll moved, no dialog or
        // modal opened, no status message, no stop.
        assert_eq!((app.scroll, app.task_scroll), (scroll, task_scroll));
        assert_eq!(
            (
                app.layout.max_scroll.get(),
                app.layout.task_max_scroll.get()
            ),
            (max_scroll, task_max_scroll)
        );
        assert!(!app.dialog_open());
        assert!(!app.stop_open());
        assert!(!app.settings_open());
        assert!(!app.run.stopping);
        assert!(app.status.is_none());
        let drawn = buffer(&app);
        assert_strip(
            &drawn,
            bottom_row(app.layout.output_area.get()),
            OUTPUT_STRIP,
            Theme::DARK.muted_text,
        );
        // The strip left the task list the moment the focus did.
        let tasks_row = bottom_row(app.layout.tasks_area.get());
        assert!(row_text(&drawn, tasks_row).trim().is_empty());

        // And back: the output frame's strip disappears the same way.
        assert_eq!(app.on_key(key(KeyCode::Tab)), Action::None);
        assert_eq!(app.focus, FrameFocus::Tasks);
        let drawn = buffer(&app);
        assert_strip(
            &drawn,
            bottom_row(app.layout.tasks_area.get()),
            TASKS_STRIP,
            Theme::DARK.muted_text,
        );
        let output_row = bottom_row(app.layout.output_area.get());
        assert!(row_text(&drawn, output_row).trim().is_empty());
    }

    #[test]
    fn every_advertised_key_does_what_its_hint_claims() {
        // The task list strip's keys, on an idle engine with a pending queue.
        {
            let mut app = app();
            assert_eq!(app.on_key(key(KeyCode::Char('a'))), Action::None);
            assert!(app.dialog_open());
            app.on_key(key(KeyCode::Esc));
            assert!(!app.dialog_open());
        }
        // `Space` opens the task reader on the selected task (T18.1), and
        // Esc closes it again.
        {
            let mut app = app();
            assert_eq!(app.on_key(key(KeyCode::Char(' '))), Action::None);
            assert!(app.open_modals().contains(&Modal::Reader));
            app.on_key(key(KeyCode::Esc));
            assert!(!app.open_modals().contains(&Modal::Reader));
        }
        {
            let mut app = app();
            assert_eq!(app.on_key(key(KeyCode::Enter)), Action::StartBuild);
        }
        // The edit keys (T4.4): `e` opens the edit dialog on the first pending
        // task, the arrows move the selection, Shift+HJKL change it and `d`
        // asks for confirmation first.
        {
            let mut app = app();
            assert_eq!(app.on_key(key(KeyCode::Char('e'))), Action::None);
            assert!(app.dialog_open());
        }
        {
            let mut app = app();
            assert_eq!(app.selected_task_index(), Some(1));
            assert_eq!(app.on_key(key(KeyCode::Down)), Action::None);
            assert_eq!(app.selected_task_index(), Some(2));
            assert_eq!(app.on_key(key(KeyCode::Char('k'))), Action::None);
            assert_eq!(app.selected_task_index(), Some(1));
        }
        // `d` opens the delete confirmation (T7.2); Enter confirms it.
        {
            let mut app = app();
            assert_eq!(app.on_key(key(KeyCode::Char('d'))), Action::None);
            assert!(app.delete_open());
            assert_eq!(
                app.on_key(key(KeyCode::Enter)),
                Action::ChangeTask {
                    id: "T1.2".into(),
                    change: TaskChange::Remove
                }
            );
        }
        for (c, change) in [
            ('K', TaskChange::MoveUp),
            ('J', TaskChange::MoveDown),
            ('L', TaskChange::Indent),
            ('H', TaskChange::Outdent),
        ] {
            let mut app = app();
            assert_eq!(
                app.on_key(key(KeyCode::Char(c))),
                Action::ChangeTask {
                    id: "T1.2".into(),
                    change
                }
            );
        }
        // A complete queue points Enter at a discovery round instead.
        {
            let mut complete = app();
            complete.apply(EngineEvent::TasksChanged {
                tasks: task::parse(&TASKS.replace("[ ]", "[x]")),
            });
            assert_eq!(complete.on_key(key(KeyCode::Enter)), Action::RunDiscovery);
        }
        // `q` is no longer advertised in the idle task list strip (T75.1),
        // but the key still quits exactly as before.
        {
            let mut app = app();
            assert_eq!(app.on_key(key(KeyCode::Char('q'))), Action::Interrupt);
        }

        // The output strip's keys, while a build runs.
        let mut app = running();
        for n in 1..=40 {
            app.apply(agent(AgentEvent::Text {
                text: format!("output line {n}"),
            }));
        }
        buffer(&app);
        assert!(app.layout.max_scroll.get() > 0);
        assert_eq!(app.on_key(key(KeyCode::Up)), Action::None);
        assert_eq!(app.scroll, 1);
        assert_eq!(app.on_key(key(KeyCode::PageUp)), Action::None);
        assert_eq!(app.scroll, 11);
        assert_eq!(app.on_key(key(KeyCode::PageDown)), Action::None);
        assert_eq!(app.scroll, 1);
        assert_eq!(app.on_key(key(KeyCode::End)), Action::None);
        assert_eq!(app.scroll, 0);

        // The busy task list strip's labels: Enter is not advertised (it is
        // refused), and q soft-stops instead of quitting.
        let mut app = running();
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, FrameFocus::Tasks);
        assert_eq!(app.on_key(key(KeyCode::Char('q'))), Action::Quit);
    }

    #[test]
    fn a_pending_soft_stop_keeps_the_add_and_delete_hints() {
        let mut app = running();
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, FrameFocus::Tasks);
        assert_eq!(app.on_key(key(KeyCode::Char('q'))), Action::Quit);
        assert!(app.run.stopping);
        let pending = buffer(&app);
        let rendered = row_text(&pending, bottom_row(app.layout.tasks_area.get()));
        // T27.1: `a` opens the add dialog during a pending soft stop too, so
        // its hint stays; T27.2: `d` deletes there too (detach lives in the
        // m menu), so its hint stays as well.
        assert!(rendered.contains("a add"), "{rendered}");
        assert!(rendered.contains("d delete"), "{rendered}");
        assert!(
            rendered.starts_with(" a add · e edit · Space read · d delete"),
            "{rendered}"
        );
        // Esc cancels the stop: the add hint stays.
        assert_eq!(
            app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Action::CancelSoftStop
        );
        let after = buffer(&app);
        let rendered = row_text(&after, bottom_row(app.layout.tasks_area.get()));
        assert!(rendered.contains("a add"), "{rendered}");
    }

    #[test]
    fn fitted_hints_keep_the_leading_hints_that_fit() {
        let hints = [
            "a add",
            "e edit",
            "d delete",
            "Enter start",
            "↑↓ select",
            "HJKL move",
            "Tab output",
        ];
        // One leading space plus ` · ` between hints: the cumulative widths
        // are 6, 15, 26, 40, 52, 64 and 77 columns.
        assert!(fitted_hints(&hints, 0).is_empty());
        assert!(fitted_hints(&hints, 5).is_empty());
        assert_eq!(fitted_hints(&hints, 6), hints[..1]);
        assert_eq!(fitted_hints(&hints, 14), hints[..1]);
        assert_eq!(fitted_hints(&hints, 15), hints[..2]);
        assert_eq!(fitted_hints(&hints, 25), hints[..2]);
        assert_eq!(fitted_hints(&hints, 26), hints[..3]);
        assert_eq!(fitted_hints(&hints, 39), hints[..3]);
        assert_eq!(fitted_hints(&hints, 40), hints[..4]);
        assert_eq!(fitted_hints(&hints, 51), hints[..4]);
        assert_eq!(fitted_hints(&hints, 52), hints[..5]);
        assert_eq!(fitted_hints(&hints, 63), hints[..5]);
        assert_eq!(fitted_hints(&hints, 64), hints[..6]);
        assert_eq!(fitted_hints(&hints, 76), hints[..6]);
        assert_eq!(fitted_hints(&hints, 77), hints);
    }

    #[test]
    fn a_narrow_frame_drops_trailing_hints_inside_its_borders() {
        // 50 columns leave the focused task list 48 inner columns: the first
        // four hints fit and everything from `Enter start` drops.
        let app = app();
        let mut terminal = Terminal::new(TestBackend::new(50, H)).unwrap();
        terminal.draw(|frame| render(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let tasks = app.layout.tasks_area.get();
        let row = bottom_row(tasks);
        let rendered = row_text(buffer, row);
        assert_eq!(
            rendered.trim_end(),
            " a add · e edit · Space read · d delete"
        );
        // The strip never reaches the frame's borders.
        assert_eq!(buffer[(tasks.x, row.y)].symbol(), "│");
        assert_eq!(buffer[(tasks.right() - 1, row.y)].symbol(), "│");
        // The unfocused output frame still has no strip.
        assert!(
            row_text(buffer, bottom_row(app.layout.output_area.get()))
                .trim()
                .is_empty()
        );
    }

    #[test]
    fn hints_strip_in_the_focused_task_list_frame() {
        let app = app();
        insta::assert_snapshot!(draw(&app, 100, 14));
    }

    #[test]
    fn hints_strip_in_the_focused_output_frame() {
        let app = running();
        insta::assert_snapshot!(draw(&app, 100, 14));
    }

    #[test]
    fn narrow_frame_truncates_the_trailing_hints() {
        let app = app();
        insta::assert_snapshot!(draw(&app, 60, 14));
    }
}

/// The delete confirmation (T7.2): `d` on a pending task opens a
/// " Delete task <id> " dialog; Enter on Delete returns the remove action.
mod delete_dialog {
    use super::*;
    use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
    use patok_tui::{Action, TaskChange, footer_button_rects};

    /// The delete dialog opened on the idle default cursor (`T1.2`).
    fn open() -> App {
        let mut app = app();
        assert_eq!(press(&mut app, KeyCode::Char('d')), Action::None);
        assert!(app.delete_open(), "the dialog must be open");
        app
    }

    fn remove() -> Action {
        Action::ChangeTask {
            id: "T1.2".into(),
            change: TaskChange::Remove,
        }
    }

    #[test]
    fn esc_cancels_without_an_action() {
        let mut app = open();
        let tasks = app.run.tasks.len();
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.delete_open());
        assert_eq!(app.run.tasks.len(), tasks);
    }

    #[test]
    fn cancel_row_cancels() {
        let mut app = open();
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(!app.delete_open());
    }

    #[test]
    fn enter_confirms_the_delete() {
        let mut app = open();
        assert_eq!(press(&mut app, KeyCode::Enter), remove());
        assert!(!app.delete_open());
    }

    #[test]
    fn other_keys_are_swallowed() {
        let mut app = open();
        for code in [
            KeyCode::Char('d'),
            KeyCode::Char('j'),
            KeyCode::Char('a'),
            KeyCode::Char('q'),
        ] {
            assert_eq!(press(&mut app, code), Action::None);
            assert!(app.delete_open(), "the dialog stays open");
            assert_eq!(app.delete.selected, 0);
        }
        assert_eq!(ctrl(&mut app, 'c'), Action::Detach);
    }

    #[test]
    fn refused_row_opens_no_dialog() {
        let mut app = app();
        app.task_cursor = Some(0);
        assert_eq!(press(&mut app, KeyCode::Char('d')), Action::None);
        assert!(!app.delete_open());
        assert_eq!(
            app.status.as_deref(),
            Some("Task T1.1 is completed and cannot be removed.")
        );
    }

    #[test]
    fn mouse_parity() {
        let click = |x, y| mouse(MouseEventKind::Down(MouseButton::Left), x, y);

        let mut app = open();
        draw(&app, 60, 16);
        let close = app.delete.close.get();
        assert_eq!(app.on_mouse(click(close.x, close.y)), Action::None);
        assert!(!app.delete_open());

        let mut app = open();
        draw(&app, 60, 16);
        let body = app.delete.body.get();
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + 1)),
            Action::None
        );
        assert_eq!(app.delete.selected, 1);
        assert!(app.delete_open());
        assert_eq!(app.on_mouse(click(body.x + 3, body.y)), remove());
        assert!(!app.delete_open());

        let mut app = open();
        draw(&app, 60, 16);
        let rects = footer_button_rects(
            app.delete.footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Cancel")],
        );
        assert_eq!(
            app.on_mouse(click(rects[1].x + 2, rects[1].y)),
            Action::None
        );
        assert!(!app.delete_open());
    }

    #[test]
    fn delete_dialog_initial() {
        insta::assert_snapshot!(draw(&open(), 60, 16));
    }

    #[test]
    fn delete_dialog_cancel_selected() {
        let mut app = open();
        press(&mut app, KeyCode::Down);
        insta::assert_snapshot!(draw(&app, 60, 16));
    }
}

/// The stop dialog (T20.1, opened with Esc while a build runs since T46.1),
/// and its three choices map to the soft stop, the interrupt and a plain close.
mod stop_dialog {
    use super::*;
    use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
    use patok_tui::Action;

    /// A running build with a started task, the state Esc opens the dialog from.
    fn running() -> App {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app.apply(EngineEvent::TaskStarted {
            id: "T1.2".into(),
            description: "add the parser for task files".into(),
        });
        app
    }

    /// The stop dialog opened over a running build (Esc, T46.1).
    fn open() -> App {
        let mut app = running();
        press(&mut app, KeyCode::Esc);
        assert!(app.stop_open(), "the dialog must be open");
        app
    }

    #[test]
    fn enter_while_idle_starts_the_build() {
        let mut app = app();
        assert_eq!(press(&mut app, KeyCode::Enter), Action::StartBuild);
        assert!(!app.stop_open());
    }

    #[test]
    fn esc_while_running_opens_the_dialog_instead() {
        let mut app = running();
        // The old `s` key no longer opens the dialog (T46.1).
        assert_eq!(press(&mut app, KeyCode::Char('s')), Action::None);
        assert!(!app.stop_open());
        assert_eq!(app.status, None);
        // Esc opens the stop dialog while a build runs.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(app.stop_open());
        assert_eq!(app.stop.selected, 0);
        assert_eq!(app.status, None);
        assert_eq!(app.run.phase, Phase::Running);
        assert!(!app.run.stopping);
        // A second Esc closes it: no second build, no state change.
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.stop_open());
        assert_eq!(app.run.phase, Phase::Running);
        assert!(!app.run.stopping);
    }

    #[test]
    fn up_down_move_the_selection() {
        let mut app = open();
        press(&mut app, KeyCode::Down);
        assert_eq!(app.stop.selected, 1);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.stop.selected, 2);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.stop.selected, 2, "clamped at the last row");
        press(&mut app, KeyCode::Up);
        assert_eq!(app.stop.selected, 1);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.stop.selected, 0);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.stop.selected, 0, "clamped at the first row");
    }

    #[test]
    fn j_k_move_the_selection() {
        let mut app = open();
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.stop.selected, 1);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.stop.selected, 2);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.stop.selected, 2, "clamped at the last row");
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.stop.selected, 1);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.stop.selected, 0);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.stop.selected, 0, "clamped at the first row");
        assert!(app.stop_open());
        assert!(!app.run.stopping);
    }

    #[test]
    fn enter_on_soft_stop_soft_stops() {
        let mut app = open();
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Quit);
        assert!(!app.stop_open());
        assert!(app.run.stopping);
        let status = app.status.as_deref().unwrap();
        assert!(
            status.contains("stops after the current task") && status.contains("app keeps running"),
            "status: {status}"
        );
    }

    #[test]
    fn enter_on_interrupt_interrupts() {
        let mut app = open();
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Interrupt);
        assert!(!app.stop_open());
        assert!(app.run.stopping);
        let status = app.status.as_deref().unwrap();
        assert!(
            status.contains("cancelled") && status.contains("keeps running"),
            "status: {status}"
        );
    }

    /// D24.1: choosing the soft stop while a NOW interrupt is already
    /// winding down changes no state or message and sends no request -- the
    /// interrupt stays an interrupt.
    #[test]
    fn soft_stop_choice_during_an_interrupt_changes_nothing() {
        let mut app = open();
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::Interrupt);
        let status = app.status.clone();

        // Esc is swallowed while stopping, so reopen the dialog through the
        // m menu's Stop entry (index 4 while a build runs).
        press(&mut app, KeyCode::Char('m'));
        for _ in 0..4 {
            press(&mut app, KeyCode::Down);
        }
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(app.stop_open());
        assert_eq!(app.stop.selected, 0);

        // The soft stop choice is inert while a stop is under way.
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(!app.stop_open());
        assert!(app.run.stopping);
        assert_eq!(app.run.stop_buttons, None);
        assert!(!app.run.soft_stop_pending);
        assert_eq!(app.status, status);
    }

    #[test]
    fn enter_on_cancel_continues() {
        let mut app = open();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        assert!(!app.stop_open());
        assert!(!app.run.stopping);
        assert_eq!(app.run.phase, Phase::Running);
        assert_eq!(app.run.current_task.as_deref(), Some("T1.2"));
    }

    #[test]
    fn esc_closes_and_the_build_continues() {
        let mut app = open();
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.stop_open());
        assert!(!app.run.stopping);
        assert_eq!(app.run.phase, Phase::Running);
        assert_eq!(app.run.current_task.as_deref(), Some("T1.2"));
    }

    #[test]
    fn other_keys_are_swallowed_while_open() {
        let mut app = open();
        let focus = app.focus;
        for code in [
            KeyCode::Char('a'),
            KeyCode::Char('d'),
            KeyCode::Char('q'),
            KeyCode::Tab,
            KeyCode::PageUp,
        ] {
            assert_eq!(press(&mut app, code), Action::None);
            assert!(app.stop_open(), "the dialog stays open");
            assert!(!app.dialog_open());
            assert!(!app.run.stopping);
            assert_eq!(app.focus, focus);
        }
        // Ctrl+C still detaches from anywhere.
        assert_eq!(ctrl(&mut app, 'c'), Action::Detach);
    }

    #[test]
    fn stop_dialog_rect_is_centered_and_inside_the_screen() {
        for (w, h) in [(80u16, 24u16), (30, 10)] {
            let screen = ratatui::layout::Rect::new(0, 0, w, h);
            let rect = patok_tui::stop_area(screen);
            assert!(
                rect.right() <= w && rect.bottom() <= h,
                "{rect:?} in {w}x{h}"
            );
            assert!(rect.width >= 54.min(w));
            assert!(rect.height >= 9.min(h));
            assert!(rect.x.abs_diff(w - rect.right()) <= 1);
            assert!(rect.y.abs_diff(h - rect.bottom()) <= 1);
            // Rendering at the same size must not panic.
            draw(&open(), w, h);
        }
    }

    #[test]
    fn stop_dialog_initial() {
        insta::assert_snapshot!(draw(&open(), 60, 16));
    }

    #[test]
    fn stop_dialog_interrupt_selected() {
        let mut app = open();
        press(&mut app, KeyCode::Down);
        insta::assert_snapshot!(draw(&app, 60, 16));
    }

    #[test]
    fn stop_dialog_cancel_selected() {
        let mut app = open();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        insta::assert_snapshot!(draw(&app, 60, 16));
    }

    /// Renders into an 80x24 TestBackend and returns the buffer, for
    /// cell-level style assertions.
    fn buffer(app: &App) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| render(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// The selected choice's colours (T118.1): the row under the selection --
    /// its marker, label and detail cells alike -- wears the highlighted-text
    /// foreground on the normal modal background, bold, while the other rows
    /// keep the label on the theme's foreground and the detail in the muted
    /// colour. Re-asserted one Down later, so two selection positions pass.
    #[test]
    fn the_selected_choice_wears_the_highlighted_text_colour() {
        use ratatui::layout::{Constraint, Layout, Rect};
        use ratatui::style::Modifier;

        let area = patok_tui::stop_area(Rect::new(0, 0, 80, 24));
        let inner = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
        let [body, _footer] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
        let mut app = open();
        for round in 0..2 {
            let buffer = buffer(&app);
            let theme = app.theme();
            for index in 0..3u16 {
                let y = body.y + index;
                let row: String = (body.x..body.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                let selected = usize::from(index) == app.stop.selected;
                let text = row.trim_end();
                let chars: Vec<char> = text.chars().collect();
                // The label ends where the muted " -- detail" span begins;
                // none of the labels or details contains a dash.
                let label_end = chars
                    .iter()
                    .position(|&c| c == '-')
                    .expect("the detail follows the label");
                for (i, _) in chars.iter().enumerate() {
                    let cell = &buffer[(body.x + i as u16, y)];
                    if cell.symbol() == " " {
                        continue;
                    }
                    if selected {
                        assert_eq!(
                            cell.style().fg,
                            Some(theme.highlighted_text),
                            "round {round}: selected row {index}'s cell {i} wears the highlight"
                        );
                        assert_eq!(
                            cell.bg, theme.background,
                            "round {round}: selected row {index}'s cell {i} keeps the background"
                        );
                        assert!(
                            cell.style().add_modifier.contains(Modifier::BOLD),
                            "round {round}: selected row {index}'s cell {i} stays bold"
                        );
                    } else {
                        let expected = if i < label_end {
                            theme.foreground
                        } else {
                            theme.muted_text
                        };
                        assert_eq!(
                            cell.style().fg,
                            Some(expected),
                            "round {round}: row {index}'s cell {i} keeps its colour"
                        );
                    }
                }
            }
            assert_eq!(press(&mut app, KeyCode::Down), Action::None);
        }
        assert_eq!(app.stop.selected, 2);
    }

    /// A pointer move over a choice row moves only the selection highlight
    /// there, without running it (T148.1): the dialog stays open, the
    /// build keeps running, and a later Enter confirms the hovered row --
    /// the full Enter path per row.
    #[test]
    fn pointer_moves_follow_the_choice_rows() {
        let mut app = open();
        draw(&app, 80, 24);
        let body = app.stop.body.get();
        assert_eq!(body, ratatui::layout::Rect::new(14, 8, 52, 6));
        for index in 0..3u16 {
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + index)),
                Action::None
            );
            assert_eq!(app.stop.selected, index as usize);
            assert!(app.stop_open());
            assert!(!app.run.stopping);
            assert_eq!(app.run.phase, Phase::Running);
            assert_eq!(app.run.current_task.as_deref(), Some("T1.2"));
        }
        // Enter on the hovered row confirms it: each row from a fresh open.
        let expected = [
            (Action::Quit, true, "stops after the current task"),
            (Action::Interrupt, true, "cancelled"),
            (Action::None, false, ""),
        ];
        for (index, (action, stopping, status_part)) in expected.iter().enumerate() {
            let mut app = open();
            draw(&app, 80, 24);
            let body = app.stop.body.get();
            assert_eq!(
                app.on_mouse(mouse(
                    MouseEventKind::Moved,
                    body.x + 3,
                    body.y + index as u16
                )),
                Action::None
            );
            assert_eq!(app.stop.selected, index);
            assert_eq!(press(&mut app, KeyCode::Enter), *action);
            assert!(!app.stop_open());
            assert_eq!(app.run.stopping, *stopping);
            if status_part.is_empty() {
                // Cancel leaves the soft-stop and interrupt statuses unset.
                assert!(app.status.is_none());
            } else {
                let status = app.status.as_deref().unwrap();
                assert!(status.contains(status_part), "status: {status}");
            }
        }
    }

    /// A left click inside a choice row is that row's Enter key verbatim
    /// (T148.1): each row's click returns exactly the action and reaches
    /// exactly the state Enter on the hovered row produces.
    #[test]
    fn clicks_run_the_hovered_row_like_enter() {
        let expected = [
            (Action::Quit, true, "stops after the current task"),
            (Action::Interrupt, true, "cancelled"),
            (Action::None, false, ""),
        ];
        for (index, (action, stopping, status_part)) in expected.iter().enumerate() {
            let mut app = open();
            draw(&app, 80, 24);
            let body = app.stop.body.get();
            assert_eq!(
                app.on_mouse(mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    body.x + 3,
                    body.y + index as u16
                )),
                *action
            );
            assert!(!app.stop_open());
            assert_eq!(app.run.stopping, *stopping);
            assert_eq!(app.stop.selected, index);
            assert_eq!(app.run.phase, Phase::Running);
            assert_eq!(app.run.current_task.as_deref(), Some("T1.2"));
            if status_part.is_empty() {
                assert!(app.status.is_none());
            } else {
                let status = app.status.as_deref().unwrap();
                assert!(status.contains(status_part), "status: {status}");
            }
        }
    }

    /// Moves and clicks that miss every choice row -- the border above the
    /// body, the title row, the footer's hint zone, the blank body padding
    /// below the choices, the shell outside -- leave the selection and the
    /// build untouched (T148.1).
    #[test]
    fn moves_and_clicks_that_miss_the_rows_change_nothing() {
        let mut app = open();
        draw(&app, 80, 24);
        let body = app.stop.body.get();
        let footer = app.stop.footer.get();
        // Hover the middle row first, so the misses below are observable.
        assert_eq!(
            app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + 1)),
            Action::None
        );
        assert_eq!(app.stop.selected, 1);
        let misses = [
            (body.x + 3, body.y - 1, "the border above the body"),
            (body.x + 3, body.y - 2, "the title row"),
            (footer.x + 1, footer.y, "the footer's hint zone"),
            (
                body.x + 3,
                body.y + 3,
                "the blank padding below the choices",
            ),
            (0, 0, "the shell outside"),
        ];
        for (column, row, where_) in misses {
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Moved, column, row)),
                Action::None,
                "{where_}"
            );
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), column, row)),
                Action::None,
                "{where_}"
            );
            assert!(app.stop_open(), "{where_}");
            assert_eq!(app.stop.selected, 1, "{where_}");
            assert!(!app.run.stopping, "{where_}");
            assert_eq!(app.run.phase, Phase::Running, "{where_}");
            assert_eq!(app.run.current_task.as_deref(), Some("T1.2"), "{where_}");
        }
    }

    /// Pointer moves while the dialog is closed are inert (T148.1): the
    /// recorded row rects are stale but nothing reads them, and no other
    /// modal's selection moves.
    #[test]
    fn pointer_moves_while_the_dialog_is_closed_change_nothing() {
        // Opened, drawn, closed with Esc: the recorded body rect stays set,
        // but moves over its rows leave every modal alone.
        let mut app = open();
        draw(&app, 80, 24);
        let body = app.stop.body.get();
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.stop_open());
        for index in 0..3u16 {
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + index)),
                Action::None
            );
            assert!(!app.stop_open());
            assert!(!app.run.stopping);
            assert!(!app.menu_open());
            assert_eq!(app.menu.selected, 0);
            assert!(!app.theme_open());
            assert_eq!(app.theme_modal.selected, 0);
            assert!(!app.settings_open());
            assert_eq!(app.overlay.focus, 0);
        }
        // A never-opened dialog's zero rect contains no position at all:
        // moves over the same screen rows stay inert there too.
        let mut app = running();
        draw(&app, 80, 24);
        assert_eq!(app.stop.body.get(), ratatui::layout::Rect::default());
        for index in 0..3u16 {
            assert_eq!(
                app.on_mouse(mouse(MouseEventKind::Moved, body.x + 3, body.y + index)),
                Action::None
            );
            assert!(!app.stop_open());
            assert!(!app.run.stopping);
            assert!(!app.menu_open());
        }
    }
}

/// The modal bottom lines' two-zone layout (T59.1, T64.1): the add-task dialog
/// and the stop dialog render their action buttons right-aligned in a fixed
/// right-hand zone and their key hints left-aligned in a left-hand zone --
/// hints without brackets in the low-emphasis footer colour, buttons with
/// their bracketed key in the button accent and their label in the theme's
/// foreground -- and every button answers a click on its rectangle with
/// exactly its key's action, while hints stay non-interactive.
mod modal_footer {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use patok_config::Theme as ThemeKey;
    use patok_tui::{Action, Theme, button_text, footer_button_rects};
    use ratatui::style::Color;
    use ratatui::style::Modifier;

    const W: u16 = 80;
    const H: u16 = 24;

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn buffer(app: &App) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
        terminal.draw(|frame| render(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// Renders at a width where the hint zone fits every hint (T62.1): at 80
    /// columns the zone gives up its width first (T59.1) and clips the tail
    /// hint, so the whole three-hint line pins at a wider terminal.
    fn buffer_wide(app: &App) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(120, H)).unwrap();
        terminal.draw(|frame| render(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn open_dialog() -> App {
        let mut app = app();
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        app
    }

    #[test]
    fn use_agent_checkbox_answers_clicks() {
        let mut app = open_dialog();
        buffer(&app);
        let r = app.dialog.agent_toggle.get();
        assert_eq!(r.height, 1);
        assert_eq!(app.on_mouse(click(r.x + 1, r.y)), Action::None);
        assert!(app.dialog.use_agent);
        assert_eq!(app.on_mouse(click(r.x + 1, r.y)), Action::None);
        assert!(!app.dialog.use_agent);
        app.on_mouse(click(r.x + 1, r.y - 1));
        assert!(!app.dialog.use_agent);
    }

    #[test]
    fn use_agent_checkbox_sits_directly_above_the_footer() {
        let mut app = open_dialog();
        buffer(&app);
        assert_eq!(
            app.dialog.agent_toggle.get().y + 1,
            app.dialog.footer.get().y
        );
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.status.is_some());
        buffer(&app);
        assert_eq!(
            app.dialog.agent_toggle.get().y + 2,
            app.dialog.footer.get().y
        );
    }

    #[test]
    fn use_agent_checkbox_ignores_clicks_while_busy() {
        let mut app = self::app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        buffer(&app);
        let r = app.dialog.agent_toggle.get();
        assert_eq!(r.height, 1);
        app.on_mouse(click(r.x + 1, r.y));
        assert!(!app.dialog.use_agent);
    }

    fn open_stop() -> App {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app.apply(EngineEvent::TaskStarted {
            id: "T1.2".into(),
            description: "add the parser for task files".into(),
        });
        press(&mut app, KeyCode::Esc);
        assert!(app.stop_open());
        app
    }

    fn themed(mut app: App, theme: ThemeKey) -> App {
        app.tui.theme = theme;
        app.tui.truecolor = Some(true);
        app
    }

    /// Asserts the two zones on one rendered bottom line (T59.1, T64.1): the
    /// hint text opens the line in the low-emphasis footer colour and without
    /// brackets, the buttons sit right-aligned each exactly the shared
    /// button text with its bracketed key in the button accent and its label
    /// in the theme's foreground (no bold), at least two blank columns
    /// separate the zones, and no cell of the left zone carries the accent or
    /// a bracket.
    fn assert_two_zones(
        buffer: &ratatui::buffer::Buffer,
        footer: ratatui::layout::Rect,
        hints: &str,
        buttons: &[(&str, &str)],
        theme: &Theme,
    ) {
        let row = footer.y;
        let line = |from: u16, to: u16| -> String {
            (from..to).map(|x| buffer[(x, row)].symbol()).collect()
        };

        // The hint zone: the hints open the line, styled with the footer
        // colour, never the accent.
        let hint = format!(" {hints}");
        let hint_width = hint.chars().count() as u16;
        assert_eq!(line(footer.x, footer.x + hint_width), hint);
        for i in 0..hint_width {
            assert_eq!(
                buffer[(footer.x + i, row)].style().fg,
                Some(theme.muted_text),
                "hint cell {i} wears the footer colour"
            );
        }

        // The button zone: right-aligned, each button exactly its shared
        // button text, its bracketed key in the accent, its label in the
        // theme's foreground (T64.1), and never bold.
        let rects = footer_button_rects(footer, buttons);
        assert_eq!(rects.len(), buttons.len(), "one rect per button");
        assert_eq!(
            rects.last().expect("buttons exist").right(),
            footer.right(),
            "the buttons are right-aligned"
        );
        for ((key, label), rect) in buttons.iter().zip(&rects) {
            assert_eq!(line(rect.x, rect.right()), button_text(key, label));
            let accent_width =
                u16::try_from(format!(" [ {key} ] ").chars().count()).unwrap_or(rect.width);
            if !label.is_empty() {
                assert_ne!(
                    theme.foreground, theme.highlighted_text,
                    "the label colour differs from the accent"
                );
            }
            for i in 0..rect.width {
                let cell = &buffer[(rect.x + i, row)];
                let expected = if i < accent_width {
                    theme.highlighted_text
                } else {
                    theme.foreground
                };
                assert_eq!(
                    cell.style().fg,
                    Some(expected),
                    "button cell {i} wears its zone's colour"
                );
                assert!(
                    !cell.style().add_modifier.contains(Modifier::BOLD),
                    "buttons are never bold"
                );
            }
        }

        // The left zone carries no accent and no bracket, and two blank
        // columns separate it from the button zone.
        let left_end = rects[0].x;
        for x in footer.x + hint_width..left_end.saturating_sub(2) {
            let cell = &buffer[(x, row)];
            assert_ne!(
                cell.style().fg,
                Some(theme.highlighted_text),
                "no hint cell wears the accent at x={x}"
            );
            assert!(
                !matches!(cell.symbol(), "[" | "]"),
                "no bracket in the hint zone at x={x}"
            );
        }
        for x in left_end.saturating_sub(2)..left_end {
            assert_eq!(buffer[(x, row)].symbol(), " ", "a gap column at x={x}");
        }
    }

    /// The footer row as `symbol|fg|bg` cells, so the snapshot pins the two
    /// zones' colours and not just their symbols.
    fn styled_footer(app: &App, footer: ratatui::layout::Rect) -> String {
        let buffer = buffer(app);
        let spell = |colour: Color| match colour {
            Color::Reset => "-".to_string(),
            Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
            Color::Indexed(i) => format!("i{i}"),
            other => format!("{other:?}"),
        };
        (footer.x..footer.right())
            .map(|x| {
                let cell = &buffer[(x, footer.y)];
                format!("{}|{}|{}", cell.symbol(), spell(cell.fg), spell(cell.bg))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn dialog_bottom_line_two_zones() {
        let mut app = open_dialog();
        // Typed text makes the confirm active (a blank one is dimmed, T5.2).
        type_text(&mut app, "x");
        let buffer = buffer_wide(&app);
        assert_two_zones(
            &buffer,
            app.dialog.footer.get(),
            "↑↓←→ move · Ctrl+U clear",
            &[("Enter", app.primary_label()), ("Esc", "Close")],
            &app.theme(),
        );
        // The queue holds pending tasks and the input is non-empty: Submit.
        assert_eq!(app.primary_label(), "Submit");
    }

    #[test]
    fn dialog_bottom_line_two_zones_in_a_palette_theme() {
        let mut app = themed(app(), ThemeKey::TokyoNightDark);
        press(&mut app, KeyCode::Char('a'));
        type_text(&mut app, "x");
        let buffer = buffer_wide(&app);
        let theme = Theme::resolve(ThemeKey::TokyoNightDark, Some(true));
        assert_two_zones(
            &buffer,
            app.dialog.footer.get(),
            "↑↓←→ move · Ctrl+U clear",
            &[("Enter", app.primary_label()), ("Esc", "Close")],
            &theme,
        );
        assert_ne!(theme.highlighted_text, Theme::DARK.highlighted_text);
        assert_ne!(theme.muted_text, Theme::DARK.muted_text);
    }

    #[test]
    fn dialog_inactive_confirm_is_dimmed_without_hint() {
        const HINT: &str = "Type a task to enable Enter";
        let text_of = |buf: &ratatui::buffer::Buffer| -> String {
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let theme = Theme::DARK;
        let mut app = open_dialog();
        let screen = text_of(&buffer(&app));
        // The inactive confirm is signalled only by the dimmed button (T6.1).
        assert!(!screen.contains(HINT), "{screen}");
        let buf = buffer_wide(&app);
        let rects = footer_button_rects(
            app.dialog.footer.get(),
            &[("Enter", app.primary_label()), ("Esc", "Close")],
        );
        for x in rects[0].x..rects[0].right() {
            assert_eq!(buf[(x, rects[0].y)].fg, theme.muted_text, "x={x}");
        }
        // The Esc button's bracketed key keeps the accent colour.
        assert_eq!(buf[(rects[1].x + 2, rects[1].y)].fg, theme.highlighted_text);

        type_text(&mut app, "x");
        let screen = text_of(&buffer(&app));
        assert!(!screen.contains(HINT), "{screen}");
        let buf = buffer_wide(&app);
        assert_eq!(buf[(rects[0].x + 2, rects[0].y)].fg, theme.highlighted_text);

        // A refused Enter still shows the refusal in the status row.
        let mut app = open_dialog();
        assert_eq!(press(&mut app, KeyCode::Enter), Action::None);
        let screen = text_of(&buffer(&app));
        assert!(
            screen.contains("Nothing to submit -- type a request first."),
            "{screen}"
        );
        assert!(!screen.contains(HINT), "{screen}");
    }

    #[test]
    fn dialog_bottom_line_buttons_answer_clicks() {
        // Enter with text submits and closes the dialog.
        let mut app = open_dialog();
        type_text(&mut app, "add a login page");
        press(&mut app, KeyCode::Tab);
        buffer(&app);
        let rects = footer_button_rects(
            app.dialog.footer.get(),
            &[("Enter", "Submit"), ("Esc", "Close")],
        );
        assert_eq!(
            app.on_mouse(click(rects[0].x + 2, rects[0].y)),
            Action::SubmitTasks("add a login page".into())
        );
        // The click takes the dialog exactly where the Enter key takes it: the
        // driver's accepted-submit flow is what closes it.
        app.on_tasks_submitted();
        assert!(!app.dialog_open());

        // Enter on an empty input keeps the dialog open with the inline refusal.
        let mut app = open_dialog();
        buffer(&app);
        let rects = footer_button_rects(
            app.dialog.footer.get(),
            &[("Enter", "Submit"), ("Esc", "Close")],
        );
        assert_eq!(
            app.on_mouse(click(rects[0].x + 5, rects[0].y)),
            Action::None
        );
        assert!(app.dialog_open());
        assert!(
            app.dialog
                .status
                .as_deref()
                .unwrap_or_default()
                .contains("Nothing to submit")
        );

        // Esc closes and keeps the typed text.
        let mut app = open_dialog();
        type_text(&mut app, "hello");
        buffer(&app);
        let rects = footer_button_rects(
            app.dialog.footer.get(),
            &[("Enter", "Submit"), ("Esc", "Close")],
        );
        assert_eq!(
            app.on_mouse(click(rects[1].x + 2, rects[1].y)),
            Action::None
        );
        assert!(!app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "hello");

        // Clicks on the hint zone and on the input area change nothing.
        let mut app = open_dialog();
        buffer(&app);
        let footer = app.dialog.footer.get();
        assert_eq!(app.on_mouse(click(footer.x + 1, footer.y)), Action::None);
        assert!(app.dialog_open());
        assert_eq!(
            app.on_mouse(click(footer.x + 1, footer.y - 5)),
            Action::None
        );
        assert!(app.dialog_open());
    }

    #[test]
    fn stop_bottom_line_two_zones() {
        let app = open_stop();
        let buffer = buffer(&app);
        assert_two_zones(
            &buffer,
            app.stop.footer.get(),
            "↑↓ move",
            &[("Enter", "Confirm"), ("Esc", "Close")],
            &app.theme(),
        );
    }

    #[test]
    fn stop_bottom_line_two_zones_in_a_palette_theme() {
        let mut app = themed(app(), ThemeKey::TokyoNightDark);
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        press(&mut app, KeyCode::Esc);
        assert!(app.stop_open());
        let buffer = buffer(&app);
        assert_two_zones(
            &buffer,
            app.stop.footer.get(),
            "↑↓ move",
            &[("Enter", "Confirm"), ("Esc", "Close")],
            &Theme::resolve(ThemeKey::TokyoNightDark, Some(true)),
        );
    }

    #[test]
    fn stop_bottom_line_buttons_answer_clicks() {
        // Enter on Soft stop soft-stops the build.
        let mut app = open_stop();
        buffer(&app);
        let rects = footer_button_rects(
            app.stop.footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Close")],
        );
        assert_eq!(
            app.on_mouse(click(rects[0].x + 3, rects[0].y)),
            Action::Quit
        );
        assert!(!app.stop_open());
        assert!(app.run.stopping);

        // Enter on Interrupt interrupts.
        let mut app = open_stop();
        press(&mut app, KeyCode::Down);
        buffer(&app);
        let rects = footer_button_rects(
            app.stop.footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Close")],
        );
        assert_eq!(
            app.on_mouse(click(rects[0].x + 3, rects[0].y)),
            Action::Interrupt
        );
        assert!(!app.stop_open());
        assert!(app.run.stopping);

        // Enter on the third row keeps the build going.
        let mut app = open_stop();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        buffer(&app);
        let rects = footer_button_rects(
            app.stop.footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Close")],
        );
        assert_eq!(
            app.on_mouse(click(rects[0].x + 3, rects[0].y)),
            Action::None
        );
        assert!(!app.stop_open());
        assert!(!app.run.stopping);
        assert_eq!(app.run.phase, Phase::Running);

        // Esc closes with no effect: the build continues.
        let mut app = open_stop();
        buffer(&app);
        let rects = footer_button_rects(
            app.stop.footer.get(),
            &[("Enter", "Confirm"), ("Esc", "Close")],
        );
        assert_eq!(
            app.on_mouse(click(rects[1].x + 2, rects[1].y)),
            Action::None
        );
        assert!(!app.stop_open());
        assert!(!app.run.stopping);
        assert_eq!(app.run.phase, Phase::Running);
        assert_eq!(app.run.current_task.as_deref(), Some("T1.2"));

        // Clicks on the hint zone and on the blank body padding below the
        // choice rows change nothing (the rows themselves answer clicks
        // since T148.1).
        let mut app = open_stop();
        buffer(&app);
        let footer = app.stop.footer.get();
        assert_eq!(app.on_mouse(click(footer.x + 1, footer.y)), Action::None);
        assert!(app.stop_open());
        assert_eq!(
            app.on_mouse(click(footer.x + 2, footer.y - 1)),
            Action::None
        );
        assert!(app.stop_open());
        assert_eq!(app.stop.selected, 0);
    }

    /// The styled footer rows in the default and a palette theme, so the
    /// accent-coloured buttons and the muted hints are pinned cell by cell.
    #[test]
    fn dialog_footer_row_styled_dark_theme() {
        let app = open_dialog();
        buffer(&app);
        insta::assert_snapshot!(styled_footer(&app, app.dialog.footer.get()));
    }

    #[test]
    fn dialog_footer_row_styled_palette_theme() {
        let mut app = themed(app(), ThemeKey::TokyoNightDark);
        press(&mut app, KeyCode::Char('a'));
        buffer(&app);
        insta::assert_snapshot!(styled_footer(&app, app.dialog.footer.get()));
    }

    #[test]
    fn stop_footer_row_styled_dark_theme() {
        let app = open_stop();
        buffer(&app);
        insta::assert_snapshot!(styled_footer(&app, app.stop.footer.get()));
    }

    #[test]
    fn stop_footer_row_styled_palette_theme() {
        let mut app = themed(app(), ThemeKey::TokyoNightDark);
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        press(&mut app, KeyCode::Esc);
        buffer(&app);
        insta::assert_snapshot!(styled_footer(&app, app.stop.footer.get()));
    }
}

/// Every modal's top-right close button (T66.1): the shared ` [ x ] ` drawn
/// in the theme's button accent on the modal's title row -- inside the modal,
/// clear of its title, down to the modal's minimum width -- and a click on
/// its rectangle runs exactly the modal's Esc key: the add-task dialog closes
/// keeping its text and the stop dialog closes leaving the build unchanged,
/// in every theme, while Esc itself behaves exactly as before.
mod close_button {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use patok_config::Theme as ThemeKey;
    use patok_tui::{
        Action, CLOSE_BUTTON_WIDTH, Theme, button_text, close_button_rect, dialog_area, stop_area,
    };
    use ratatui::layout::{Position, Rect};
    use ratatui::style::Color;

    const W: u16 = 80;
    const H: u16 = 24;

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn buffer(app: &App, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn open_dialog() -> App {
        let mut app = app();
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog_open());
        app
    }

    fn open_stop() -> App {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app.apply(EngineEvent::TaskStarted {
            id: "T1.2".into(),
            description: "add the parser for task files".into(),
        });
        press(&mut app, KeyCode::Esc);
        assert!(app.stop_open());
        app
    }

    fn themed(mut app: App, theme: ThemeKey) -> App {
        app.tui.theme = theme;
        app.tui.truecolor = Some(true);
        app
    }

    /// Asserts one modal's title row: the close button sits flush inside the
    /// modal's top-right corner, spells the shared button text with every
    /// cell in the given theme's button accent, and the modal's title text
    /// survives intact to its left. Returns the button's rect.
    fn assert_close_button(
        buffer: &ratatui::buffer::Buffer,
        modal: Rect,
        title: &str,
        theme: &Theme,
    ) -> Rect {
        let close = close_button_rect(modal);
        assert_ne!(close, Rect::default(), "the modal fits the button");
        assert_eq!(close.y, modal.y, "on the title row");
        assert_eq!(
            close.right(),
            modal.right() - 1,
            "one column short of the top-right corner"
        );
        assert!(modal.contains(Position::new(close.x, close.y)));
        assert!(modal.contains(Position::new(close.right() - 1, close.y)));
        let line = |from: u16, to: u16| -> String {
            (from..to).map(|x| buffer[(x, close.y)].symbol()).collect()
        };
        assert_eq!(line(close.x, close.right()), button_text("x", ""));
        for i in 0..close.width {
            assert_eq!(
                buffer[(close.x + i, close.y)].style().fg,
                Some(theme.highlighted_text),
                "button cell {i} wears the accent"
            );
        }
        let title_row = line(modal.x + 1, close.x);
        assert!(
            title_row.contains(title),
            "title {title:?} intact in {title_row:?}"
        );
        close
    }

    /// The close button row as `symbol|fg|bg` cells, so the snapshot pins the
    /// accent-coloured button and not just its symbols.
    fn styled_close_row(buffer: &ratatui::buffer::Buffer, close: Rect) -> String {
        let spell = |colour: Color| match colour {
            Color::Reset => "-".to_string(),
            Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
            Color::Indexed(i) => format!("i{i}"),
            other => format!("{other:?}"),
        };
        (close.x..close.right())
            .map(|x| {
                let cell = &buffer[(x, close.y)];
                format!("{}|{}|{}", cell.symbol(), spell(cell.fg), spell(cell.bg))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn close_button_rect_sits_top_right_and_is_zero_when_too_narrow() {
        let modal = Rect::new(10, 5, 60, 20);
        let close = close_button_rect(modal);
        assert_eq!(
            close,
            Rect::new(
                modal.right() - 1 - CLOSE_BUTTON_WIDTH,
                modal.y,
                CLOSE_BUTTON_WIDTH,
                1
            )
        );
        assert!(modal.contains(Position::new(close.x, close.y)));
        assert!(modal.contains(Position::new(close.right() - 1, close.y)));
        // A modal too narrow to hold the button inside its borders records no
        // rect: nothing renders and no real position falls inside a zero rect.
        assert_eq!(
            close_button_rect(Rect::new(0, 0, CLOSE_BUTTON_WIDTH + 1, 9)),
            Rect::default()
        );
        assert_ne!(
            close_button_rect(Rect::new(0, 0, CLOSE_BUTTON_WIDTH + 2, 9)),
            Rect::default()
        );
    }

    #[test]
    fn dialog_shows_the_close_button_top_right() {
        let app = open_dialog();
        let buffer = buffer(&app, W, H);
        let modal = dialog_area(Rect::new(0, 0, W, H));
        assert_close_button(&buffer, modal, "What do you want to do?", &app.theme());
        // The renderer records exactly the rect the hit-test computes.
        assert_eq!(app.dialog.close.get(), close_button_rect(modal));
    }

    #[test]
    fn dialog_close_button_recolours_with_the_theme() {
        let app = themed(open_dialog(), ThemeKey::TokyoNightDark);
        let buffer = buffer(&app, W, H);
        let modal = dialog_area(Rect::new(0, 0, W, H));
        let theme = Theme::resolve(ThemeKey::TokyoNightDark, Some(true));
        assert_close_button(&buffer, modal, "What do you want to do?", &theme);
        assert_ne!(theme.highlighted_text, Theme::DARK.highlighted_text);
    }

    #[test]
    fn stop_dialog_shows_the_close_button_top_right() {
        let app = open_stop();
        let buffer = buffer(&app, W, H);
        let modal = stop_area(Rect::new(0, 0, W, H));
        assert_close_button(&buffer, modal, "Stop build", &app.theme());
        assert_eq!(app.stop.close.get(), close_button_rect(modal));
    }

    /// Both modals keep their title and button apart at their minimum width:
    /// the dialog at 60 columns, the stop dialog at 54 (the smallest screens
    /// clamp the modal to the full screen).
    #[test]
    fn close_button_fits_the_modals_at_their_minimum_widths() {
        let app = open_dialog();
        let narrow = buffer(&app, 60, 20);
        assert_close_button(
            &narrow,
            Rect::new(0, 0, 60, 20),
            "What do you want to do?",
            &app.theme(),
        );

        let app = open_stop();
        let narrow = buffer(&app, 54, 9);
        assert_close_button(&narrow, Rect::new(0, 0, 54, 9), "Stop build", &app.theme());
    }

    #[test]
    fn dialog_close_button_click_runs_esc() {
        // A click on the button closes the dialog keeping the typed text.
        let mut app = open_dialog();
        type_text(&mut app, "add a login page");
        buffer(&app, W, H);
        let close = app.dialog.close.get();
        assert_eq!(app.on_mouse(click(close.x + 3, close.y)), Action::None);
        assert!(!app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "add a login page");

        // Esc takes exactly the same path with the same outcome.
        let mut app = open_dialog();
        type_text(&mut app, "add a login page");
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.dialog_open());
        assert_eq!(app.dialog.editor.text(), "add a login page");

        // Clicks on the title row outside the button and on the modal's body
        // change nothing.
        let mut app = open_dialog();
        buffer(&app, W, H);
        let close = app.dialog.close.get();
        assert_eq!(app.on_mouse(click(close.x - 1, close.y)), Action::None);
        assert!(app.dialog_open());
        assert_eq!(app.on_mouse(click(close.x + 3, close.y + 5)), Action::None);
        assert!(app.dialog_open());
    }

    #[test]
    fn stop_close_button_click_runs_esc() {
        // A click closes the dialog leaving the build unchanged.
        let mut app = open_stop();
        buffer(&app, W, H);
        let close = app.stop.close.get();
        assert_eq!(app.on_mouse(click(close.x + 3, close.y)), Action::None);
        assert!(!app.stop_open());
        assert!(!app.run.stopping);
        assert_eq!(app.run.phase, Phase::Running);
        assert_eq!(app.run.current_task.as_deref(), Some("T1.2"));

        // Esc closes it the same way.
        let mut app = open_stop();
        assert_eq!(press(&mut app, KeyCode::Esc), Action::None);
        assert!(!app.stop_open());
        assert!(!app.run.stopping);
        assert_eq!(app.run.current_task.as_deref(), Some("T1.2"));

        // A click on the choices leaves the dialog open and the selection put.
        let mut app = open_stop();
        press(&mut app, KeyCode::Down);
        buffer(&app, W, H);
        let close = app.stop.close.get();
        assert_eq!(app.on_mouse(click(close.x - 2, close.y + 4)), Action::None);
        assert!(app.stop_open());
        assert_eq!(app.stop.selected, 1);
    }

    /// The dialog's styled close-button row in the default and a palette
    /// theme, so the accent-coloured ` [ x ] ` is pinned cell by cell in both.
    #[test]
    fn dialog_close_button_row_styled_dark_theme() {
        let app = open_dialog();
        let buffer = buffer(&app, W, H);
        insta::assert_snapshot!(styled_close_row(
            &buffer,
            close_button_rect(dialog_area(Rect::new(0, 0, W, H)))
        ));
    }

    #[test]
    fn dialog_close_button_row_styled_palette_theme() {
        let mut app = themed(app(), ThemeKey::TokyoNightDark);
        press(&mut app, KeyCode::Char('a'));
        let buffer = buffer(&app, W, H);
        insta::assert_snapshot!(styled_close_row(
            &buffer,
            close_button_rect(dialog_area(Rect::new(0, 0, W, H)))
        ));
    }
}

/// Cell-level rendering for the theme snapshots: every cell as
/// `symbol|foreground|background`, so a snapshot captures the colours, not
/// just the layout.
mod theme {
    use super::{App, Terminal, draw};
    use patok_config::Theme as ThemeKey;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    const W: u16 = 80;
    const H: u16 = 24;

    fn draw_styled(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
        terminal.draw(|frame| super::render(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let spell = |colour: Color| match colour {
            Color::Reset => "-".to_string(),
            Color::Rgb(r, g, b) => format!("{r},{g},{b}"),
            Color::Indexed(i) => format!("i{i}"),
            other => format!("{other:?}"),
        };
        (0..H)
            .map(|y| {
                (0..W)
                    .map(|x| {
                        let cell = &buffer[(x, y)];
                        format!("{}|{}|{}", cell.symbol(), spell(cell.fg), spell(cell.bg))
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn themed(theme: ThemeKey) -> App {
        let mut app = super::app();
        app.tui.theme = theme;
        app.tui.truecolor = Some(true);
        app
    }

    /// The dark and light variants keep the exact same symbol layout -- the
    /// theme recolours the shell without touching its structure.
    #[test]
    fn dark_and_light_themes_keep_the_same_layout() {
        let dark = draw(&themed(ThemeKey::TokyoNightDark), W, H);
        let light = draw(&themed(ThemeKey::CatppuccinLatte), W, H);
        assert_eq!(dark, light);
        // And both restyle the whole frame: the theme's background shows up and
        // no cell keeps the terminal-default style.
        for (theme, background) in [
            (ThemeKey::TokyoNightDark, "26,27,38"),
            (ThemeKey::CatppuccinLatte, "239,241,245"),
        ] {
            let styled = draw_styled(&themed(theme));
            assert!(
                styled.contains(&format!("|{background}")),
                "the {theme:?} frame background never appears"
            );
            assert!(
                !styled.contains("|-|-"),
                "a cell kept the terminal-default style under {theme:?}"
            );
        }
    }

    #[test]
    fn tokyo_night_dark_recolours_the_shell() {
        insta::assert_snapshot!(draw_styled(&themed(ThemeKey::TokyoNightDark)));
    }

    #[test]
    fn catppuccin_latte_recolours_the_shell() {
        insta::assert_snapshot!(draw_styled(&themed(ThemeKey::CatppuccinLatte)));
    }
}

/// The pipeline rail (T50.1, T53.1): the one rendering of the engine's
/// pipeline state, vertical in every engine state, its colours through a
/// plan-then-build run, the standalone tiles' flags and the frame behaviour
/// around the fixed column.
mod pipeline {
    use super::*;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use patok_core::pipeline::{Stage, Tile, TileStatus};
    use patok_tui::Theme;
    use patok_tui::{Action, FrameFocus, RailDetail, TileId, rail_detail, rail_tile_rects};
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier};

    /// Today's stages with the given statuses and muted standalone tiles.
    fn stage_state(plan: TileStatus, build: TileStatus) -> PipelineState {
        PipelineState {
            stages: vec![
                Tile {
                    stage: Stage::Plan,
                    status: plan,
                },
                Tile {
                    stage: Stage::Build,
                    status: build,
                },
            ],
            ..PipelineState::today()
        }
    }

    /// The full stage rail (research, plan, build, review) with the given
    /// statuses.
    fn full_stage_state(
        research: TileStatus,
        plan: TileStatus,
        build: TileStatus,
        review: TileStatus,
    ) -> PipelineState {
        PipelineState {
            stages: vec![
                Tile {
                    stage: Stage::Research,
                    status: research,
                },
                Tile {
                    stage: Stage::Plan,
                    status: plan,
                },
                Tile {
                    stage: Stage::Build,
                    status: build,
                },
                Tile {
                    stage: Stage::Review,
                    status: review,
                },
            ],
            ..PipelineState::today()
        }
    }

    /// The research stage runs before the plan stage (T68.1): the RESEARCH tile
    /// is accent and bold while the session runs, then green once the plan
    /// stage takes over, with the stages after it still muted.
    #[test]
    fn the_research_tile_lights_up_active_then_done() {
        let theme = Theme::DARK;
        let mut app = running_app();

        app.apply(EngineEvent::PipelineChanged {
            state: full_stage_state(
                TileStatus::Active,
                TileStatus::Pending,
                TileStatus::Pending,
                TileStatus::Pending,
            ),
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Research)),
            ("[ R ]".to_string(), Some(theme.highlighted_text), true)
        );
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Plan)),
            ("[ P ]".to_string(), Some(theme.muted_text), false)
        );

        app.apply(EngineEvent::PipelineChanged {
            state: full_stage_state(
                TileStatus::Done,
                TileStatus::Active,
                TileStatus::Pending,
                TileStatus::Pending,
            ),
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Research)),
            ("[ R ]".to_string(), Some(theme.success), false)
        );
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Plan)),
            ("[ P ]".to_string(), Some(theme.highlighted_text), true)
        );
    }

    /// A running build: the phase flips, a task starts and the focus moves to
    /// the agent output frame, so the shell draws the vertical rail.
    fn running_app() -> App {
        let mut app = app();
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        app.apply(EngineEvent::TaskStarted {
            id: "T1.2".into(),
            description: "add the parser for task files".into(),
        });
        app
    }

    /// A moved-pointer event at (column, row).
    fn moved(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// A left-click event at (column, row).
    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// A wheel event at (column, row).
    fn wheel(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// The tile's drawn cells at its rect: the trimmed text, the foreground
    /// colour and whether any cell is bold.
    fn tile_cells(buffer: &ratatui::buffer::Buffer, rect: Rect) -> (String, Option<Color>, bool) {
        let mut text = String::new();
        let mut fg = None;
        let mut bold = false;
        for x in rect.x..rect.right() {
            let cell = &buffer[(x, rect.y)];
            text.push_str(cell.symbol());
            fg = fg.or(cell.style().fg);
            bold = bold || cell.style().add_modifier.contains(Modifier::BOLD);
        }
        (text.trim().to_string(), fg, bold)
    }

    /// The tile's rect in the last-rendered rail, reading the same rect math
    /// the renderer draws through.
    fn tile_rect(app: &App, id: TileId) -> Rect {
        let area = app.layout.pipeline_area.get();
        rail_tile_rects(app, area)
            .iter()
            .find(|(tile, _)| *tile == id)
            .map(|(_, rect)| *rect)
            .expect("the tile renders")
    }

    /// 20 done tasks then 20 pending ones, so the task list has room to scroll.
    fn long_queue() -> String {
        let mut text = String::new();
        for n in 1..=20 {
            text.push_str(&format!("- [x] T9.{n}: done thing {n}\n"));
        }
        for n in 21..=40 {
            text.push_str(&format!("- [ ] T9.{n}: later thing {n}\n"));
        }
        text
    }

    /// The tiles and their colours follow the pipeline state through a
    /// plan-then-build run: the plan stage accent and bold while it runs, then
    /// green once the build stage takes over.
    #[test]
    fn the_tiles_follow_the_pipeline_state_through_a_plan_then_build_run() {
        let theme = Theme::DARK;
        let mut app = running_app();

        // The plan stage runs: Plan is accent and bold, the stage after it
        // is muted.
        app.apply(EngineEvent::PipelineChanged {
            state: stage_state(TileStatus::Active, TileStatus::Pending),
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Plan)),
            ("[ Plan ]".to_string(), Some(theme.highlighted_text), true)
        );
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Build)),
            ("[ Build ]".to_string(), Some(theme.muted_text), false)
        );

        // The build stage runs: Plan went green, Build is accent and bold.
        app.apply(EngineEvent::PipelineChanged {
            state: stage_state(TileStatus::Done, TileStatus::Active),
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Plan)),
            ("[ Plan ]".to_string(), Some(theme.success), false)
        );
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Build)),
            ("[ Build ]".to_string(), Some(theme.highlighted_text), true)
        );
    }

    /// The review tile lights around the reviewer's session (T70.1): pending
    /// while the earlier stages run, accent and bold while the reviewer
    /// reviews, green once the review is done -- and a skipped review goes
    /// straight to green, its dash living in the task-line indicator.
    #[test]
    fn the_review_tile_is_active_while_the_reviewer_runs_then_done() {
        let theme = Theme::DARK;
        let mut app = running_app();

        // The builder runs: the review tile is still pending.
        app.apply(EngineEvent::PipelineChanged {
            state: full_stage_state(
                TileStatus::Done,
                TileStatus::Done,
                TileStatus::Active,
                TileStatus::Pending,
            ),
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Review)),
            ("[ R ]".to_string(), Some(theme.muted_text), false)
        );

        // The reviewer runs: the review tile is accent and bold.
        app.apply(EngineEvent::PipelineChanged {
            state: full_stage_state(
                TileStatus::Done,
                TileStatus::Done,
                TileStatus::Done,
                TileStatus::Active,
            ),
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Review)),
            ("[ R ]".to_string(), Some(theme.highlighted_text), true)
        );

        // The review is done: green, like a skipped review's tile.
        app.apply(EngineEvent::PipelineChanged {
            state: full_stage_state(
                TileStatus::Done,
                TileStatus::Done,
                TileStatus::Done,
                TileStatus::Done,
            ),
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Review)),
            ("[ R ]".to_string(), Some(theme.success), false)
        );
    }

    /// The DI tile reflects its flag: DISCOVER muted in sprint
    /// mode, accent while a round runs and green after one ran.
    #[test]
    fn the_standalone_tiles_reflect_their_flags() {
        let theme = Theme::DARK;

        // Sprint mode, engine idle: DI renders muted in the rail.
        let mut app = app();
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Discover)),
            ("[ D ]".to_string(), Some(theme.muted_text), false)
        );

        // A discovery round runs: DI is accent and bold in the rail.
        app.apply(EngineEvent::DiscoveryChanged { discovering: true });
        app.apply(EngineEvent::PipelineChanged {
            state: PipelineState {
                discover: TileStatus::Active,
                ..stage_state(TileStatus::Muted, TileStatus::Muted)
            },
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Discover)),
            (
                "[ Discover ]".to_string(),
                Some(theme.highlighted_text),
                true
            )
        );

        // The round ran in this session: DI turns green.
        app.apply(EngineEvent::DiscoveryChanged { discovering: false });
        app.apply(EngineEvent::PipelineChanged {
            state: PipelineState {
                discover: TileStatus::Done,
                ..stage_state(TileStatus::Muted, TileStatus::Muted)
            },
        });
        let buffer = draw_buffer(&app);
        assert_eq!(
            tile_cells(&buffer, tile_rect(&app, TileId::Discover)),
            ("[ Discover ]".to_string(), Some(theme.success), false)
        );
    }

    /// A pointer move over a rail tile is inert (T87.1): the hover action is
    /// gone, so nothing changes -- no tile name lands in the status line, and
    /// neither the frame focus nor either scroll moves.
    #[test]
    fn a_pointer_move_over_the_rail_changes_nothing() {
        let mut shell = running_app();
        shell.apply(EngineEvent::PipelineChanged {
            state: stage_state(TileStatus::Active, TileStatus::Pending),
        });
        draw_buffer(&shell);

        // The pointer crosses the plan and discover tiles: no action, no focus
        // or scroll change, and the status line keeps its key hints.
        for id in [TileId::Plan, TileId::Discover] {
            let rect = tile_rect(&shell, id);
            assert_eq!(shell.on_mouse(moved(rect.x + 2, rect.y)), Action::None);
        }
        assert_eq!(shell.focus, FrameFocus::Output);
        assert_eq!((shell.scroll, shell.task_scroll), (0, 0));
        let hints = draw(&shell, 130, 24).lines().last().unwrap().to_string();
        assert!(hints.contains(" menu"), "{hints}");
        assert!(!hints.contains(" stop build "), "{hints}");
        assert!(!hints.trim_end().ends_with("Plan"), "{hints}");
        assert!(!hints.trim_end().ends_with("Discover"), "{hints}");

        // The same holds while idle.
        let mut idle = app();
        draw_buffer(&idle);
        let rect = tile_rect(&idle, TileId::Build);
        assert_eq!(idle.on_mouse(moved(rect.x + 6, rect.y)), Action::None);
        let status = draw(&idle, 130, 24).lines().last().unwrap().to_string();
        assert!(
            status.trim_start().starts_with("[ Enter ] start"),
            "{status}"
        );
        assert!(!status.trim_end().ends_with("Build"), "{status}");
    }

    /// The tile rects are where the tiles are drawn: all on the rail's row,
    /// left to right, and the detail follows the width.
    #[test]
    fn the_tile_rects_follow_the_drawn_rail() {
        let app = app();
        for (width, detail, text) in [
            (60, RailDetail::Mode, ["R", "P", "B", "R", "D"]),
            (
                80,
                RailDetail::Brackets,
                ["[ R ]", "[ P ]", "[ B ]", "[ R ]", "[ D ]"],
            ),
        ] {
            let buffer = draw_buffer_of(&app, width, 24);
            let area = app.layout.pipeline_area.get();
            assert_eq!(area, Rect::new(0, 0, width, 1));
            assert_eq!(rail_detail(&app, width), detail);
            let rects = rail_tile_rects(&app, area);
            assert_eq!(rects.len(), 5);
            let mut previous = 0;
            for ((_, rect), text) in rects.iter().zip(text) {
                assert_eq!(rect.y, 0);
                assert!(rect.x >= previous, "tiles run left to right");
                previous = rect.right();
                assert_eq!(tile_cells(&buffer, *rect).0, text);
            }
        }
        // A terminal narrower than the line clips the tail tile.
        assert!(rail_tile_rects(&app, Rect::new(0, 0, 30, 1)).len() < 5);
    }

    /// The status word wears its state's colour on the rail: Stopping in
    /// green while a stop or restart winds down (the engine is still busy),
    /// Running in green while the engine is busy (session, planner or
    /// discovery round), Stopped in neutral otherwise.
    #[test]
    fn the_rail_status_word_wears_the_state_colour() {
        let theme = Theme::DARK;
        // The whole status word on the rail's row, after the leading "─ ",
        // and the foreground every one of its cells wears.
        let word = |app: &App| {
            let buffer = draw_buffer(app);
            let mut text = String::new();
            let mut fg = None;
            for x in 2u16..80 {
                let cell = &buffer[(x, 0)];
                if cell.symbol() == " " {
                    break;
                }
                text.push_str(cell.symbol());
                let cell_fg = cell.style().fg;
                assert!(fg.is_none() || fg == cell_fg, "one word, one colour");
                fg = cell_fg;
            }
            (text, fg)
        };
        let mut app = app();
        assert_eq!(word(&app), ("Stopped".into(), Some(theme.chip_neutral)));
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        assert_eq!(word(&app), ("Running".into(), Some(theme.success)));
        app.apply(EngineEvent::PlanningChanged { planning: true });
        assert_eq!(word(&app), ("Running".into(), Some(theme.success)));
        app.apply(EngineEvent::PlanningChanged { planning: false });
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Startup,
        });
        // A discovery round on an idle Startup engine.
        app.apply(EngineEvent::DiscoveryChanged { discovering: true });
        assert_eq!(word(&app), ("Running".into(), Some(theme.success)));
        app.apply(EngineEvent::DiscoveryChanged { discovering: false });
        // A stop still winding down reads Stopping, in the busy colour.
        app.run.stopping = true;
        assert_eq!(word(&app), ("Stopping".into(), Some(theme.success)));
        // The phase reading Running again (a second q, an interrupt) does not
        // flip the word back while the stop winds down.
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Running,
        });
        assert_eq!(word(&app), ("Stopping".into(), Some(theme.success)));
        app.run.stopping = false;
        assert_eq!(word(&app), ("Running".into(), Some(theme.success)));
        app.apply(EngineEvent::PhaseChanged {
            phase: Phase::Startup,
        });
        assert_eq!(word(&app), ("Stopped".into(), Some(theme.chip_neutral)));
    }

    /// The smallest window the layout is designed for -- 43 columns by 10
    /// rows: the rail at its minimal detail, the focused frame at 5 content
    /// lines and the other one collapsed to its single line with the button
    /// that brings it back.
    #[test]
    fn the_minimal_window_with_the_output_expanded() {
        let mut app = running_app();
        app.apply(EngineEvent::AgentChanged {
            agent: "reviewer".into(),
            started_ms: 0,
        });
        let screen = draw(&app, 43, 10);
        assert_eq!(app.layout.output_area.get().height, 7);
        assert_eq!(app.layout.tasks_area.get().height, 1);
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn the_minimal_window_with_the_tasks_expanded() {
        let mut app = running_app();
        app.apply(EngineEvent::AgentChanged {
            agent: "reviewer".into(),
            started_ms: 0,
        });
        app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.focus, FrameFocus::Tasks);
        let screen = draw(&app, 43, 10);
        assert_eq!(app.layout.output_area.get().height, 1);
        assert_eq!(app.layout.tasks_area.get().height, 7);
        insta::assert_snapshot!(screen);
    }

    /// The rail line never steals the frame focus or a scroll: the wheel
    /// over it changes nothing, the wheel over the task list frame still
    /// scrolls it, and a click inside a frame still focuses it.
    #[test]
    fn the_rail_line_keeps_the_frame_focus_and_wheel_behaviour() {
        let mut app = running_app();
        app.apply(EngineEvent::TasksChanged {
            tasks: task::parse(&long_queue()),
        });
        for n in 1..=30 {
            app.apply(agent(AgentEvent::Text {
                text: format!("output line {n}"),
            }));
        }
        draw_buffer(&app);
        let output = app.layout.output_area.get();
        let tasks = app.layout.tasks_area.get();
        assert_eq!(app.focus, FrameFocus::Output);
        assert!(app.layout.max_scroll.get() > 0);
        assert!(app.layout.task_max_scroll.get() > 0);
        // The frames start right below the rail line and span the width.
        assert_eq!((output.x, output.y), (0, 1));
        assert_eq!((tasks.x, output.width, tasks.width), (0, 80, 80));

        // A wheel step over the rail scrolls nothing and moves nothing.
        app.on_mouse(wheel(MouseEventKind::ScrollUp, 10, 0));
        assert_eq!((app.scroll, app.task_scroll), (0, 0));
        assert_eq!(app.focus, FrameFocus::Output);

        // A wheel step over the narrower task list frame still scrolls it.
        app.on_mouse(wheel(MouseEventKind::ScrollUp, tasks.x + 2, tasks.y + 3));
        assert_eq!((app.scroll, app.task_scroll), (0, 1));

        // A click inside a frame still focuses it.
        app.on_mouse(click(tasks.x + 2, tasks.y + 3));
        assert_eq!(app.focus, FrameFocus::Tasks);
    }

    /// The pipeline's four states as snapshots: the idle, planning, running
    /// and discovery rails. The idle rail reads Stopped; the planning,
    /// running and discovery rails all read Running.
    #[test]
    fn idle_rail_with_every_tile_muted() {
        let app = app();
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn planning_rail() {
        let mut app = app();
        app.apply(EngineEvent::AgentChanged {
            agent: "planner".into(),
            started_ms: 0,
        });
        app.apply(EngineEvent::PlanningChanged { planning: true });
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn running_rail_mid_plan_then_build() {
        let mut app = running_app();
        app.apply(EngineEvent::PipelineChanged {
            state: stage_state(TileStatus::Active, TileStatus::Pending),
        });
        insta::assert_snapshot!(draw(&app, 80, 24));
    }

    #[test]
    fn discovery_rail_with_the_discover_tile_accent() {
        let mut app = app();
        app.apply(EngineEvent::DiscoveryChanged { discovering: true });
        app.apply(EngineEvent::PipelineChanged {
            state: PipelineState {
                discover: TileStatus::Active,
                ..stage_state(TileStatus::Muted, TileStatus::Muted)
            },
        });
        insta::assert_snapshot!(draw(&app, 80, 24));
    }
}

fn started(provider: &str, model: Option<&str>, slot: AgentSlot) -> EngineEvent {
    EngineEvent::AgentStarted {
        agent: "discovery".into(),
        provider: provider.into(),
        model: model.map(str::to_string),
        prompt: String::new(),
        slot: Some(slot),
    }
}

fn delta(text: &str, slot: AgentSlot) -> EngineEvent {
    EngineEvent::Agent {
        event: AgentEvent::TextDelta { text: text.into() },
        slot: Some(slot),
    }
}

/// An app in the `Labelled` main-stream mode, the way headless attaches
/// (T29.1): slotted output keeps its `[n]` labels on the main stream.
fn labelled_app() -> App {
    App::with_main_stream(
        snapshot(TASKS).build(),
        "0.1.0".into(),
        patok_tui::MainStream::Labelled,
    )
}

/// Two agents streaming at once get a tab each plus the orchestrator's, which
/// comes first and is selected by default; keys and clicks switch, and the
/// view never moves by itself (T29.1).
#[test]
fn agent_tabs_switch_by_key_click_and_orchestrator_start() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    let mut app = app();
    app.apply(EngineEvent::DiscoveryChanged { discovering: true });
    app.apply(started("claude", Some("claude-sonnet-5-5"), one));
    app.apply(started("vibe", None, two));
    app.apply(delta("alpha ", one));
    app.apply(delta("beta", two));
    app.apply(delta("gamma", one));

    // The orchestrator tab comes first and is selected by default, so the
    // frame shows the main stream: the started lines stay, the members'
    // own output does not.
    let screen = draw(&app, 80, 14);
    assert!(
        screen.contains(" orchestrator  claude-sonnet ●  vibe ● "),
        "{screen}"
    );
    assert!(screen.contains("Discovery 1 started"), "{screen}");
    assert!(!screen.contains("alpha"), "{screen}");
    assert_eq!(
        app.run.tabs.as_ref().unwrap().selected,
        AgentSlot::Orchestrator
    );

    // Right reaches agent 1, whose tab holds its own output.
    press(&mut app, KeyCode::Right);
    assert_eq!(app.run.tabs.as_ref().unwrap().selected, one);
    let screen = draw(&app, 80, 14);
    assert!(screen.contains("alpha gamma"), "{screen}");
    assert!(!screen.contains("beta"), "{screen}");

    // The orchestrator's start does not move a picked view.
    app.apply(started("claude", None, AgentSlot::Orchestrator));
    assert_eq!(app.run.tabs.as_ref().unwrap().selected, one);

    // A click switches tabs too.
    draw(&app, 80, 14);
    let area = app
        .layout
        .tab_areas
        .borrow()
        .iter()
        .find(|(slot, _)| *slot == two)
        .map(|(_, area)| *area)
        .expect("agent 2's tab is drawn");
    app.on_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.x,
        area.y,
    ));
    assert_eq!(app.run.tabs.as_ref().unwrap().selected, two);

    // A single-agent run has no tabs.
    app.apply(EngineEvent::AgentStarted {
        agent: "builder".into(),
        provider: "claude".into(),
        model: None,
        prompt: String::new(),
        slot: None,
    });
    assert!(app.run.tabs.is_none());
    draw(&app, 80, 14);
    assert!(app.layout.tab_areas.borrow().is_empty());
}

/// T29.1: the view never moves by itself, and every fan-out opens fresh tabs
/// -- also after a fan-out in which all members failed, with the same role
/// and the same providers.
#[test]
fn the_view_never_moves_by_itself_and_a_new_fan_out_opens_fresh_tabs() {
    let mut app = app();
    app.apply(started("claude", None, AgentSlot::Agent(1)));
    app.apply(started("vibe", None, AgentSlot::Agent(2)));
    // The members' starts leave the view on the orchestrator tab.
    assert_eq!(
        app.run.tabs.as_ref().unwrap().selected,
        AgentSlot::Orchestrator
    );
    app.apply(started("claude", None, AgentSlot::Orchestrator));
    assert_eq!(
        app.run.tabs.as_ref().unwrap().selected,
        AgentSlot::Orchestrator
    );

    // Every member reports Failed: the group closes.
    for member in [1u32, 2] {
        app.apply(EngineEvent::MemberFinished {
            member,
            outcome: SessionOutcome::Failed,
        });
    }
    app.apply(EngineEvent::DiscoveryChanged { discovering: false });
    let old_id = app.run.tabs.as_ref().unwrap().id;

    // The next fan-out -- the same role with the same providers -- opens a
    // fresh group with fresh tabs, the orchestrator selected.
    app.apply(started("claude", None, AgentSlot::Agent(1)));
    let tabs = app.run.tabs.as_ref().unwrap();
    assert_ne!(tabs.id, old_id, "a new fan-out opens a fresh group");
    assert_eq!(tabs.tabs.len(), 2);
    assert_eq!(tabs.selected, AgentSlot::Orchestrator);
    assert!(
        tabs.tabs.iter().all(|tab| tab.outcome.is_none()),
        "the fresh tabs carry no outcome"
    );
}

/// The shared pane, which headless prints, keeps each agent's lines whole and
/// labelled however their deltas interleave; headless attaches in the
/// `Labelled` main-stream mode (T29.1).
#[test]
fn interleaved_agents_make_whole_labelled_lines() {
    let mut app = labelled_app();
    app.apply(delta("one ", AgentSlot::Agent(1)));
    app.apply(delta("two\n", AgentSlot::Agent(2)));
    app.apply(delta("done\nrest", AgentSlot::Agent(1)));
    app.run.output.flush_partial();
    let lines: Vec<&str> = app
        .run
        .output
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(lines, ["[2] two", "[1] one done", "[1] rest"]);
}

/// T29.1: the orchestrator tab is the main stream itself: the earlier history
/// continues there and the orchestrator's own output carries no prefix.
#[test]
fn the_orchestrator_tab_is_the_main_stream_with_unprefixed_output() {
    let mut app = app();
    // Earlier history, before any fan-out.
    app.apply(EngineEvent::TaskStarted {
        id: "T1.1".into(),
        description: "add the parser".into(),
    });
    app.apply(EngineEvent::Agent {
        event: AgentEvent::Text {
            text: "earlier history".into(),
        },
        slot: None,
    });
    // A fan-out starts; the orchestrator tab is selected by default.
    app.apply(started("claude", None, AgentSlot::Agent(1)));
    app.apply(started("claude", None, AgentSlot::Orchestrator));
    // The orchestrator's own output reaches the main stream unprefixed.
    app.apply(EngineEvent::Agent {
        event: AgentEvent::TextDelta {
            text: "orchestrator text".into(),
        },
        slot: Some(AgentSlot::Orchestrator),
    });
    app.apply(EngineEvent::Agent {
        event: AgentEvent::TextDelta {
            text: " continues".into(),
        },
        slot: Some(AgentSlot::Orchestrator),
    });

    let tabs = app.run.tabs.as_ref().unwrap();
    assert_eq!(tabs.selected, AgentSlot::Orchestrator);
    // The orchestrator tab's own pane is never fed: it is the main stream.
    let orchestrator = tabs
        .tabs
        .iter()
        .find(|t| t.slot == AgentSlot::Orchestrator)
        .unwrap();
    assert!(orchestrator.pane.is_empty());

    // The main stream holds the earlier history and the orchestrator's
    // unprefixed text.
    let texts: Vec<&str> = app
        .run
        .output
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect();
    assert!(texts.contains(&"── T1.1: add the parser"), "{texts:?}");
    assert!(texts.contains(&"earlier history"), "{texts:?}");
    assert!(texts.contains(&"orchestrator text continues"), "{texts:?}");
    assert!(
        !texts.iter().any(|t| t.starts_with("[orchestrator]")),
        "{texts:?}"
    );

    // The frame shows the main stream while the orchestrator tab is selected.
    app.focus = FrameFocus::Output;
    let screen = draw(&app, 80, 14);
    assert!(screen.contains("earlier history"), "{screen}");
    assert!(screen.contains("orchestrator text continues"), "{screen}");
}

/// T29.1: a member's prompt, text and tool lines stay off the main stream and
/// live only on its tab; the started and finished lines remain in the main
/// stream.
#[test]
fn member_output_stays_on_its_tab_and_out_of_the_main_stream() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    let mut app = app();
    app.apply(EngineEvent::AgentStarted {
        agent: "discovery".into(),
        provider: "claude".into(),
        model: None,
        prompt: "member one prompt".into(),
        slot: Some(one),
    });
    app.apply(EngineEvent::AgentStarted {
        agent: "discovery".into(),
        provider: "vibe".into(),
        model: None,
        prompt: "member two prompt".into(),
        slot: Some(two),
    });
    app.apply(EngineEvent::Agent {
        event: AgentEvent::Text {
            text: "member one text".into(),
        },
        slot: Some(one),
    });
    app.apply(EngineEvent::Agent {
        event: AgentEvent::ToolUse {
            name: "Bash".into(),
            input: "ls".into(),
        },
        slot: Some(two),
    });
    app.apply(EngineEvent::AgentFinished {
        agent: "discovery".into(),
        outcome: SessionOutcome::Finished,
        duration_ms: 1000,
        slot: Some(one),
    });

    // The main stream: the started and finished lines, none of the members'
    // own output.
    let texts: Vec<&str> = app
        .run
        .output
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect();
    assert!(texts.contains(&"Discovery 1 started (claude)"), "{texts:?}");
    assert!(texts.contains(&"Discovery 2 started (vibe)"), "{texts:?}");
    assert!(
        texts.contains(&"Discovery 1 finished in 1 sec"),
        "{texts:?}"
    );
    for absent in [
        "member one prompt",
        "member two prompt",
        "member one text",
        "▸ Bash ls",
    ] {
        assert!(
            !texts.contains(&absent),
            "the main stream holds {absent:?}: {texts:?}"
        );
    }

    // Each member tab holds its own prompt, text and tool lines.
    let tabs = app.run.tabs.as_ref().unwrap();
    let tab1 = tabs.tabs.iter().find(|t| t.slot == one).unwrap();
    let tab2 = tabs.tabs.iter().find(|t| t.slot == two).unwrap();
    let texts1: Vec<&str> = tab1.pane.lines.iter().map(|l| l.text.as_str()).collect();
    let texts2: Vec<&str> = tab2.pane.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(texts1.contains(&"member one prompt"), "{texts1:?}");
    assert!(texts1.contains(&"member one text"), "{texts1:?}");
    assert!(!texts1.contains(&"member two prompt"), "{texts1:?}");
    assert!(texts2.contains(&"member two prompt"), "{texts2:?}");
    assert!(texts2.contains(&"▸ Bash ls"), "{texts2:?}");
    assert!(!texts2.contains(&"member one text"), "{texts2:?}");
}

/// T29.1: a multipass reviewer starts once per pass on the same slot; the
/// passes share one tab and no new group opens between them.
#[test]
fn multipass_passes_share_one_tab() {
    let one = AgentSlot::Agent(1);
    let mut app = app();
    app.apply(started("claude", None, one));
    app.apply(started("vibe", None, AgentSlot::Agent(2)));
    let id = app.run.tabs.as_ref().unwrap().id;
    // Pass one ends; pass two starts on the same slot.
    app.apply(EngineEvent::AgentFinished {
        agent: "discovery".into(),
        outcome: SessionOutcome::Finished,
        duration_ms: 1000,
        slot: Some(one),
    });
    app.apply(started("claude", None, one));
    app.apply(delta("pass two text", one));

    let tabs = app.run.tabs.as_ref().unwrap();
    assert_eq!(tabs.id, id, "no new group between passes");
    assert_eq!(tabs.tabs.len(), 3, "the orchestrator plus two members");
    // The tab kept its output across the passes and shows both starts.
    let tab1 = tabs.tabs.iter().find(|t| t.slot == one).unwrap();
    let texts: Vec<&str> = tab1.pane.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(texts.contains(&"pass two text"), "{texts:?}");
    assert_eq!(
        texts.iter().filter(|t| t.contains("started")).count(),
        2,
        "{texts:?}"
    );
}

/// T29.1: tabs appearing or going while the main stream is shown never move
/// the view; a scroll resets only when the shown member pane changes.
#[test]
fn the_scroll_is_kept_when_tabs_appear() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    for i in 0..30 {
        app.apply(EngineEvent::Agent {
            event: AgentEvent::Text {
                text: format!("line {i}"),
            },
            slot: None,
        });
    }
    app.scroll = 5;
    // A fan-out starts: the tabs appear, the orchestrator tab stays selected.
    app.apply(started("claude", None, AgentSlot::Agent(1)));
    app.apply(started("vibe", None, AgentSlot::Agent(2)));
    assert_eq!(app.scroll, 5, "the main stream's scroll is kept");
    assert_eq!(
        app.run.tabs.as_ref().unwrap().selected,
        AgentSlot::Orchestrator
    );
    // The tabs go away again: still no move.
    app.apply(EngineEvent::AgentStarted {
        agent: "builder".into(),
        provider: "claude".into(),
        model: None,
        prompt: String::new(),
        slot: None,
    });
    assert_eq!(app.scroll, 5, "the scroll survives the tabs going");

    // A scroll made in a member pane resets when that pane is replaced.
    app.apply(started("claude", None, AgentSlot::Agent(1)));
    press(&mut app, KeyCode::Right);
    assert_eq!(app.run.tabs.as_ref().unwrap().selected, AgentSlot::Agent(1));
    app.scroll = 3;
    app.apply(EngineEvent::MemberFinished {
        member: 1,
        outcome: SessionOutcome::Failed,
    });
    assert_eq!(app.scroll, 3, "the member's own events keep its scroll");
    app.apply(started("claude", None, AgentSlot::Agent(1)));
    assert_eq!(app.scroll, 0, "a replaced member pane resets the scroll");
}

/// T29.1: a reattach replays the recent events into the tabs -- the
/// orchestrator first, then the members in order, the orchestrator selected --
/// with the main stream filtered and the outcomes restored.
#[test]
fn a_reattach_replays_the_tabs_through_the_recent_events() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    let recent = vec![
        EngineEvent::TaskStarted {
            id: "T1.1".into(),
            description: "add the parser".into(),
        },
        started("claude", Some("claude-sonnet-5-5"), one),
        started("vibe", None, two),
        delta("member one text", one),
        delta("member two text", two),
        EngineEvent::Agent {
            event: AgentEvent::TextDelta {
                text: "orchestrator text".into(),
            },
            slot: Some(AgentSlot::Orchestrator),
        },
        EngineEvent::MemberFinished {
            member: 1,
            outcome: SessionOutcome::Finished,
        },
        EngineEvent::MemberFinished {
            member: 2,
            outcome: SessionOutcome::Failed,
        },
    ];
    let app = App::with_main_stream(
        snapshot(TASKS).recent(recent).build(),
        "0.1.0".into(),
        patok_tui::MainStream::Shell,
    );

    let tabs = app.run.tabs.as_ref().expect("the replay rebuilds the tabs");
    let slots: Vec<AgentSlot> = tabs.tabs.iter().map(|t| t.slot).collect();
    assert_eq!(slots, [AgentSlot::Orchestrator, one, two]);
    assert_eq!(tabs.selected, AgentSlot::Orchestrator);
    // The outcomes survived the replay.
    let tab1 = tabs.tabs.iter().find(|t| t.slot == one).unwrap();
    let tab2 = tabs.tabs.iter().find(|t| t.slot == two).unwrap();
    assert_eq!(tab1.outcome, Some(SessionOutcome::Finished));
    assert_eq!(tab2.outcome, Some(SessionOutcome::Failed));
    // The main stream holds the history and the orchestrator's unprefixed
    // text, but not the members' output.
    let texts: Vec<&str> = app
        .run
        .output
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect();
    assert!(texts.contains(&"── T1.1: add the parser"), "{texts:?}");
    assert!(texts.contains(&"orchestrator text"), "{texts:?}");
    assert!(!texts.contains(&"member one text"), "{texts:?}");
    assert!(!texts.contains(&"member two text"), "{texts:?}");
    // The member tabs hold their own output.
    let texts1: Vec<&str> = tab1.pane.lines.iter().map(|l| l.text.as_str()).collect();
    let texts2: Vec<&str> = tab2.pane.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(texts1.contains(&"member one text"), "{texts1:?}");
    assert!(texts2.contains(&"member two text"), "{texts2:?}");
}

/// T29.1: the recent-event ring may have dropped a member's AgentStarted; a
/// member-slot event recreates the missing tab (and a missing group with an
/// empty role), and the next AgentStarted fills the role and provider in
/// instead of replacing the group.
#[test]
fn a_reattach_recreates_a_tab_whose_start_was_evicted() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    // Member 1's AgentStarted fell out of the ring; member 2's start and both
    // members' output survived.
    let recent = vec![
        started("vibe", None, two),
        delta("member one text", one),
        delta("member two text", two),
    ];
    let mut app = App::with_main_stream(
        snapshot(TASKS).recent(recent).build(),
        "0.1.0".into(),
        patok_tui::MainStream::Shell,
    );
    {
        let tabs = app
            .run
            .tabs
            .as_ref()
            .expect("the replay rebuilds the group");
        let slots: Vec<AgentSlot> = tabs.tabs.iter().map(|t| t.slot).collect();
        assert_eq!(slots, [AgentSlot::Orchestrator, one, two]);
        // The recreated tab holds the output that survived, with no provider
        // yet: the label falls back to "agent".
        let tab1 = tabs.tabs.iter().find(|t| t.slot == one).unwrap();
        let texts: Vec<&str> = tab1.pane.lines.iter().map(|l| l.text.as_str()).collect();
        assert!(texts.contains(&"member one text"), "{texts:?}");
        assert_eq!(tab1.label(), "agent");
    }
    // The next AgentStarted joins the recreated group and fills the tab in.
    let id = app.run.tabs.as_ref().unwrap().id;
    app.apply(started("claude", Some("claude-sonnet-5-5"), one));
    let tabs = app.run.tabs.as_ref().unwrap();
    assert_eq!(tabs.id, id, "the start joins the recreated group");
    let tab1 = tabs.tabs.iter().find(|t| t.slot == one).unwrap();
    assert_eq!(tab1.label(), "claude-sonnet");
    let texts: Vec<&str> = tab1.pane.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(
        texts.contains(&"member one text"),
        "the tab kept its output: {texts:?}"
    );

    // With no AgentStarted in the ring at all, the first member-slot event
    // recreates the group with an empty role, which the next start fills in.
    let recent = vec![delta("member one text", one)];
    let mut app = App::with_main_stream(
        snapshot(TASKS).recent(recent).build(),
        "0.1.0".into(),
        patok_tui::MainStream::Shell,
    );
    let id = app.run.tabs.as_ref().unwrap().id;
    app.apply(started("claude", None, one));
    let tabs = app.run.tabs.as_ref().unwrap();
    assert_eq!(tabs.id, id, "the start fills the empty role in");
    let tab1 = tabs.tabs.iter().find(|t| t.slot == one).unwrap();
    assert_eq!(tab1.label(), "claude");
}

/// R29.4: a replay that evicted a member's AgentStarted can leave the
/// rebuilt group closed while a member still runs; a member tab the replay
/// fallback adds without an outcome reopens the group, so the running
/// member's next multipass AgentStarted joins it instead of replacing it
/// and losing both tabs' output and the picked tab.
#[test]
fn a_replayed_member_tab_reopens_the_group() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    // Member 1's AgentStarted fell out of the ring; its output and outcome
    // survived, and so did member 2's output -- but not its start.
    let recent = vec![
        delta("member one text", one),
        EngineEvent::MemberFinished {
            member: 1,
            outcome: SessionOutcome::Finished,
        },
        delta("member two text", two),
    ];
    let mut app = App::with_main_stream(
        snapshot(TASKS).recent(recent).build(),
        "0.1.0".into(),
        patok_tui::MainStream::Shell,
    );
    app.focus = FrameFocus::Output;
    let id = app.run.tabs.as_ref().unwrap().id;
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.run.tabs.as_ref().unwrap().selected, two);

    // Member 2's next multipass AgentStarted joins the reopened group.
    app.apply(started("vibe", None, two));
    let tabs = app.run.tabs.as_ref().unwrap();
    assert_eq!(tabs.id, id, "the start joins the reopened group");
    assert_eq!(tabs.selected, two, "the picked tab survives");
    let tab1 = tabs.tabs.iter().find(|t| t.slot == one).unwrap();
    let tab2 = tabs.tabs.iter().find(|t| t.slot == two).unwrap();
    assert_eq!(tab1.outcome, Some(SessionOutcome::Finished));
    let texts1: Vec<&str> = tab1.pane.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(texts1.contains(&"member one text"), "{texts1:?}");
    let texts2: Vec<&str> = tab2.pane.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(texts2.contains(&"member two text"), "{texts2:?}");
    assert_eq!(tab2.title(), "vibe ●");

    // The reopened group still closes normally once every member reported.
    app.apply(EngineEvent::MemberFinished {
        member: 2,
        outcome: SessionOutcome::Finished,
    });
    app.apply(started("claude", None, one));
    assert_ne!(
        app.run.tabs.as_ref().unwrap().id,
        id,
        "a start after all members reported opens a fresh group"
    );
}

/// R29.4: a replayed MemberFinished for a member whose tab the ring evicted
/// creates that tab with its outcome in the existing group, so the group
/// still closes once every member has reported.
#[test]
fn a_replayed_member_finished_creates_the_missing_tab() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    // Member 2's AgentStarted and output fell out of the ring; only its
    // outcome survived.
    let recent = vec![
        delta("member one text", one),
        EngineEvent::MemberFinished {
            member: 2,
            outcome: SessionOutcome::Failed,
        },
    ];
    let mut app = App::with_main_stream(
        snapshot(TASKS).recent(recent).build(),
        "0.1.0".into(),
        patok_tui::MainStream::Shell,
    );
    {
        let tabs = app
            .run
            .tabs
            .as_ref()
            .expect("the replay rebuilds the group");
        let slots: Vec<AgentSlot> = tabs.tabs.iter().map(|t| t.slot).collect();
        assert_eq!(slots, [AgentSlot::Orchestrator, one, two]);
        let tab1 = tabs.tabs.iter().find(|t| t.slot == one).unwrap();
        let tab2 = tabs.tabs.iter().find(|t| t.slot == two).unwrap();
        assert_eq!(tab1.outcome, None, "member 1 still runs");
        assert_eq!(tab2.outcome, Some(SessionOutcome::Failed));
        assert_eq!(tab2.title(), "agent ✘");
        assert!(
            tab2.pane.lines.is_empty(),
            "no output survived for member 2: {:?}",
            tab2.pane.lines
        );
    }

    // Member 1 still runs, so its next start joins the group.
    let id = app.run.tabs.as_ref().unwrap().id;
    app.apply(started("claude", None, one));
    assert_eq!(
        app.run.tabs.as_ref().unwrap().id,
        id,
        "member 1 is still running: the start joins the group"
    );

    // Once member 1 reports too, the group closes and the next start opens
    // a fresh one.
    app.apply(EngineEvent::MemberFinished {
        member: 1,
        outcome: SessionOutcome::Finished,
    });
    app.apply(started("claude", None, one));
    assert_ne!(
        app.run.tabs.as_ref().unwrap().id,
        id,
        "a start after all members reported opens a fresh group"
    );
}

/// T29.2: a member tab's title carries a static status symbol -- `●` in
/// progress, `✓` done, `✘` failed or cancelled -- and the orchestrator tab
/// carries none (SPEC section 7). The symbol depends only on
/// `MemberFinished`, never on `AgentFinished`, so it stays `●` across a
/// multipass reviewer's passes and flips only when the member reports.
#[test]
fn member_tab_titles_carry_a_static_status_symbol() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    let mut app = app();
    app.focus = FrameFocus::Output;
    app.apply(started("claude", Some("claude-sonnet-5-5"), one));
    app.apply(started("vibe", None, two));

    let title_of = |app: &App, slot: AgentSlot| {
        app.run
            .tabs
            .as_ref()
            .unwrap()
            .tabs
            .iter()
            .find(|t| t.slot == slot)
            .unwrap()
            .title()
    };

    // In progress: `●` on both members, none on the orchestrator.
    assert_eq!(title_of(&app, one), "claude-sonnet ●");
    assert_eq!(title_of(&app, two), "vibe ●");
    assert_eq!(title_of(&app, AgentSlot::Orchestrator), "orchestrator");
    let screen = draw(&app, 80, 14);
    assert!(
        screen.contains(" orchestrator  claude-sonnet ●  vibe ● "),
        "{screen}"
    );

    // Several started/finished pairs on one slot (a multipass reviewer's
    // passes): the symbol stays `●` -- an AgentFinished never flips it.
    for _ in 0..3 {
        app.apply(EngineEvent::AgentFinished {
            agent: "discovery".into(),
            outcome: SessionOutcome::Finished,
            duration_ms: 1000,
            slot: Some(one),
        });
        app.apply(started("claude", Some("claude-sonnet-5-5"), one));
        assert_eq!(
            title_of(&app, one),
            "claude-sonnet ●",
            "the symbol stays in progress between passes"
        );
    }

    // `✓` appears only after MemberFinished, for both success spellings.
    app.apply(EngineEvent::MemberFinished {
        member: 1,
        outcome: SessionOutcome::Finished,
    });
    assert_eq!(title_of(&app, one), "claude-sonnet ✓");
    assert_eq!(title_of(&app, two), "vibe ●");

    // `✘` for a failed and a cancelled member.
    app.apply(EngineEvent::MemberFinished {
        member: 2,
        outcome: SessionOutcome::Failed,
    });
    assert_eq!(title_of(&app, two), "vibe ✘");
    let screen = draw(&app, 80, 14);
    assert!(
        screen.contains(" orchestrator  claude-sonnet ✓  vibe ✘ "),
        "{screen}"
    );

    // A fresh fan-out reopens in-progress tabs; a cancelled member shows `✘`.
    app.apply(started("claude", None, AgentSlot::Agent(1)));
    app.apply(started("vibe", None, AgentSlot::Agent(2)));
    assert_eq!(title_of(&app, one), "claude ●");
    app.apply(EngineEvent::MemberFinished {
        member: 2,
        outcome: SessionOutcome::Cancelled,
    });
    assert_eq!(title_of(&app, two), "vibe ✘");
    // The orchestrator never carries a symbol, whatever the members report.
    assert_eq!(title_of(&app, AgentSlot::Orchestrator), "orchestrator");
}

/// T29.2: the status symbols survive a reattach replay -- a member whose
/// `MemberFinished` is in the recent events shows `✓` or `✘`, one still
/// running shows `●`, and the orchestrator shows none.
#[test]
fn the_status_symbols_survive_a_reattach_replay() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    let three = AgentSlot::Agent(3);
    let recent = vec![
        started("claude", Some("claude-sonnet-5-5"), one),
        started("vibe", None, two),
        started("codex", None, three),
        EngineEvent::MemberFinished {
            member: 1,
            outcome: SessionOutcome::Finished,
        },
        EngineEvent::MemberFinished {
            member: 2,
            outcome: SessionOutcome::Cancelled,
        },
    ];
    let app = App::with_main_stream(
        snapshot(TASKS).recent(recent).build(),
        "0.1.0".into(),
        patok_tui::MainStream::Shell,
    );
    let tabs = app.run.tabs.as_ref().expect("the replay rebuilds the tabs");
    let title_of = |slot: AgentSlot| tabs.tabs.iter().find(|t| t.slot == slot).unwrap().title();
    assert_eq!(title_of(AgentSlot::Orchestrator), "orchestrator");
    assert_eq!(title_of(one), "claude-sonnet ✓");
    assert_eq!(title_of(two), "vibe ✘");
    assert_eq!(title_of(three), "codex ●");
}

/// T12.1: in a two-agent run each tab shows its own prompt after its started
/// line and not the other agent's. Prompt cells render in the notice colour.
#[test]
fn agent_tabs_show_each_agents_own_prompt_after_its_started_line() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    let mut app = app();
    app.apply(EngineEvent::DiscoveryChanged { discovering: true });

    // Agent 1 starts with its prompt.
    app.apply(EngineEvent::AgentStarted {
        agent: "discovery".into(),
        provider: "claude".into(),
        model: None,
        prompt: "alpha prompt line".into(),
        slot: Some(one),
    });
    // Agent 2 starts with its own prompt.
    app.apply(EngineEvent::AgentStarted {
        agent: "discovery".into(),
        provider: "vibe".into(),
        model: None,
        prompt: "beta prompt line".into(),
        slot: Some(two),
    });

    let tabs = app.run.tabs.as_ref().expect("two agents make tabs");
    // Three tabs: the orchestrator (created first), then agents 1 and 2.
    assert_eq!(tabs.tabs.len(), 3);

    // Find the tabs for agents 1 and 2 by slot.
    let tab1 = tabs
        .tabs
        .iter()
        .find(|t| t.slot == one)
        .expect("agent 1 tab exists");
    let tab2 = tabs
        .tabs
        .iter()
        .find(|t| t.slot == two)
        .expect("agent 2 tab exists");

    // Tab 1 shows its own prompt after its started line, not agent 2's.
    let tab1_lines: Vec<&str> = tab1.pane.lines.iter().map(|l| l.text.as_str()).collect();
    let started1 = tab1_lines
        .iter()
        .position(|l| l.contains("started"))
        .expect("tab 1 has a started line");
    assert!(
        tab1_lines[started1 + 1..].contains(&"alpha prompt line"),
        "tab 1 shows its own prompt: {tab1_lines:?}"
    );
    assert!(
        !tab1_lines.contains(&"beta prompt line"),
        "tab 1 does not show agent 2's prompt: {tab1_lines:?}"
    );

    // Tab 2 shows its own prompt after its started line, not agent 1's.
    let tab2_lines: Vec<&str> = tab2.pane.lines.iter().map(|l| l.text.as_str()).collect();
    let started2 = tab2_lines
        .iter()
        .position(|l| l.contains("started"))
        .expect("tab 2 has a started line");
    assert!(
        tab2_lines[started2 + 1..].contains(&"beta prompt line"),
        "tab 2 shows its own prompt: {tab2_lines:?}"
    );
    assert!(
        !tab2_lines.contains(&"alpha prompt line"),
        "tab 2 does not show agent 1's prompt: {tab2_lines:?}"
    );

    // The prompt lines carry the Notice kind (the yellow notice colour).
    for tab in &tabs.tabs {
        for line in &tab.pane.lines {
            if line.text.contains("prompt line") {
                assert_eq!(
                    line.kind,
                    patok_core::output::LineKind::Notice,
                    "prompt lines are Notice kind: {line:?}"
                );
            }
        }
    }
}

/// T29.3: the engine's waiting line shows in the main output stream and on
/// no agent member tab (SPEC section 7).
#[test]
fn the_waiting_line_shows_in_the_main_stream_and_on_no_member_tab() {
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);
    let mut app = app();
    app.apply(EngineEvent::DiscoveryChanged { discovering: true });
    app.apply(started("claude", None, one));
    app.apply(started("vibe", None, two));
    app.apply(EngineEvent::AwaitingMembers { count: 2 });

    // The main stream holds the line.
    let main_lines: Vec<&str> = app
        .run
        .output
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect();
    assert!(
        main_lines.contains(&"Waiting for 2 sub-agents to finish…"),
        "the main stream shows the waiting line: {main_lines:?}"
    );

    // No member tab holds it.
    let tabs = app.run.tabs.as_ref().expect("two agents make tabs");
    for tab in &tabs.tabs {
        let tab_lines: Vec<&str> = tab.pane.lines.iter().map(|l| l.text.as_str()).collect();
        assert!(
            !tab_lines.iter().any(|l| l.contains("Waiting for")),
            "tab {:?} must not show the waiting line: {tab_lines:?}",
            tab.slot
        );
    }

    // The frame renders the line while the orchestrator tab (the main
    // stream) is selected.
    let screen = draw(&app, 80, 14);
    assert!(
        screen.contains("Waiting for 2 sub-agents to finish…"),
        "{screen}"
    );

    // A member tab selected shows its own output without the line.
    press(&mut app, KeyCode::Right);
    assert_eq!(app.run.tabs.as_ref().unwrap().selected, one);
    let screen = draw(&app, 80, 14);
    assert!(
        !screen.contains("Waiting for"),
        "a member tab never shows the waiting line: {screen}"
    );
}
