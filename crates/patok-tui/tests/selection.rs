//! The mouse drag selection over the agent output (T23.1): the extracted
//! text of multi-line and wrapped selections, selections while output
//! arrives or the view scrolls mid-drag, plain clicks, the clearing rules,
//! the content cases (thinking markdown, CJK columns) and the open modals.

mod support;

use std::collections::BTreeMap;

use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use patok_core::event::{AgentEvent, AgentSlot, EngineEvent};
use patok_tui::{Action, App, FrameFocus};
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;

use support::{draw, draw_buffer_of, mouse, press};

const TASKS: &str = "## Group 1\n- [ ] T1.1: scaffold the workspace\n- [ ] T1.2: add the parser\n";

fn app() -> App {
    support::app(TASKS, "", BTreeMap::new(), None)
}

/// One unslotted agent delta, the way a streaming agent feeds the pane.
fn delta(app: &mut App, text: &str) {
    app.apply(EngineEvent::Agent {
        event: AgentEvent::TextDelta { text: text.into() },
        slot: None,
    });
}

/// One agent delta tagged with a slot, feeding that agent's tab.
fn slotted_delta(app: &mut App, text: &str, slot: AgentSlot) {
    app.apply(EngineEvent::Agent {
        event: AgentEvent::TextDelta { text: text.into() },
        slot: Some(slot),
    });
}

fn started(app: &mut App, slot: AgentSlot) {
    app.apply(EngineEvent::AgentStarted {
        agent: "builder".into(),
        provider: "claude".into(),
        model: None,
        prompt: String::new(),
        slot: Some(slot),
    });
}

fn down(app: &mut App, x: u16, y: u16) -> Action {
    app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y))
}

fn drag(app: &mut App, x: u16, y: u16) -> Action {
    app.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x, y))
}

fn up(app: &mut App, x: u16, y: u16) -> Action {
    app.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, y))
}

/// The (x, y) of the first cell of `needle` in the buffer, scanning row by
/// row. A wide char matches its lead cell; the empty trailing cell it leaves
/// behind is skipped.
fn find(buffer: &Buffer, needle: &str) -> (u16, u16) {
    let chars: Vec<char> = needle.chars().collect();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            let mut cx = x;
            let mut matched = true;
            for c in &chars {
                if cx >= buffer.area.width || buffer[(cx, y)].symbol() != c.to_string() {
                    matched = false;
                    break;
                }
                cx += 1;
                while cx < buffer.area.width && buffer[(cx, y)].symbol().is_empty() {
                    cx += 1;
                }
            }
            if matched {
                return (x, y);
            }
        }
    }
    panic!("needle {needle:?} not found in the buffer");
}

/// Whether every cell of `needle`'s first occurrence carries the REVERSED
/// modifier -- the selection highlight (an ASCII needle: one cell per char).
fn all_reversed(buffer: &Buffer, needle: &str) -> bool {
    let (x, y) = find(buffer, needle);
    needle.chars().enumerate().all(|(i, c)| {
        let cell = &buffer[(x + i as u16, y)];
        cell.symbol() == c.to_string() && cell.modifier.contains(Modifier::REVERSED)
    })
}

/// Whether no cell of `needle`'s first occurrence carries REVERSED.
fn none_reversed(buffer: &Buffer, needle: &str) -> bool {
    let (x, y) = find(buffer, needle);
    needle.chars().enumerate().all(|(i, c)| {
        let cell = &buffer[(x + i as u16, y)];
        cell.symbol() != c.to_string() || !cell.modifier.contains(Modifier::REVERSED)
    })
}

/// A long line that wraps at 38 columns plus two short lines, the last
/// carrying trailing spaces: the wrap and the trim the extraction must undo.
const WRAPPED: &str = "alpha beta gamma delta epsilon zeta eta theta\nshort one   \nshort two\n";
const WRAPPED_TEXT: &str = "alpha beta gamma delta epsilon zeta eta theta\nshort one\nshort two";

#[test]
fn drag_selects_multiple_lines_and_joins_wrapped_rows() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(&mut app, WRAPPED);
    let buffer = draw_buffer_of(&app, 40, 24);
    // The long line wraps onto rows 2-3, "short one" sits on row 4 and
    // "short two" on row 5, all inside the text rect that starts at (1, 2).
    assert_eq!(find(&buffer, "alpha"), (1, 2));
    assert_eq!(find(&buffer, "a theta"), (1, 3));
    assert_eq!(find(&buffer, "short one"), (1, 4));
    assert_eq!(find(&buffer, "short two"), (1, 5));

    // Press on the first char and drag to the right border column of the
    // "short two" row: the clamp keeps the head inside the text, past the
    // line's last char.
    assert_eq!(down(&mut app, 1, 2), Action::None);
    assert_eq!(drag(&mut app, 39, 5), Action::None);
    // Wrapped rows join back into their line, lines join with \n, the
    // trailing spaces are trimmed, and no border or scroll bar cell appears.
    assert_eq!(up(&mut app, 39, 5), Action::Copy(WRAPPED_TEXT.into()));
    assert_eq!(
        app.status.as_deref(),
        Some("Copied 3 lines to the clipboard.")
    );
}

#[test]
fn a_drag_ending_in_the_task_frame_copies_only_output_text() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(&mut app, WRAPPED);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert_eq!(find(&buffer, "alpha"), (1, 2));

    down(&mut app, 1, 2);
    // The drag ends on a task row, below the output frame: the head clamps
    // to the end of the last visible row.
    let (tx, ty) = find(&buffer, "scaffold");
    assert_eq!(drag(&mut app, tx, ty), Action::None);
    let copied = up(&mut app, tx, ty);
    assert_eq!(copied, Action::Copy(WRAPPED_TEXT.into()));
    let Action::Copy(text) = copied else {
        unreachable!()
    };
    assert!(!text.contains('│'));
    assert!(!text.contains("scaffold"));
    assert!(!text.contains("T1.1"));
}

#[test]
fn a_selection_survives_output_arriving_mid_drag() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    // Twelve lines fill the twelve text rows exactly.
    delta(
        &mut app,
        "line 01\nline 02\nline 03\nline 04\nline 05\nline 06\nline 07\nline 08\nline 09\nline 10\nline 11\nline 12\n",
    );
    let buffer = draw_buffer_of(&app, 40, 24);
    assert_eq!(find(&buffer, "line 01"), (1, 2));
    assert_eq!(find(&buffer, "line 12"), (1, 13));

    // Press on "line 02" and drag onto the last char of "line 03".
    down(&mut app, 1, 3);
    drag(&mut app, 7, 4);

    // More output arrives; the auto-follow view moves one row down-screen.
    delta(&mut app, "line 13\n");
    let buffer = draw_buffer_of(&app, 40, 24);
    // The highlight moved with the selected text, not with the screen cells.
    assert_eq!(find(&buffer, "line 02"), (1, 2));
    assert!(all_reversed(&buffer, "line 02"));
    assert!(all_reversed(&buffer, "line 03"));
    assert!(none_reversed(&buffer, "line 04"));

    // Releasing at the same cell never re-resolves the head, so the copy is
    // the pre-append selection.
    assert_eq!(up(&mut app, 7, 4), Action::Copy("line 02\nline 03".into()));
}

#[test]
fn a_selection_survives_a_wheel_step_mid_drag() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    // Fourteen lines overflow the twelve text rows by two.
    delta(
        &mut app,
        "line 01\nline 02\nline 03\nline 04\nline 05\nline 06\nline 07\nline 08\nline 09\nline 10\nline 11\nline 12\nline 13\nline 14\n",
    );
    let buffer = draw_buffer_of(&app, 40, 24);
    // Auto-follow shows the last twelve: "line 03" on row 2.
    assert_eq!(find(&buffer, "line 03"), (1, 2));

    down(&mut app, 1, 2);
    drag(&mut app, 7, 3);

    // A wheel step over the output frame scrolls the view one row.
    assert_eq!(
        app.on_mouse(mouse(MouseEventKind::ScrollUp, 10, 5)),
        Action::None
    );
    let buffer = draw_buffer_of(&app, 40, 24);
    // The selected text moved down-screen and the highlight followed it.
    assert_eq!(find(&buffer, "line 03"), (1, 3));
    assert!(all_reversed(&buffer, "line 03"));
    assert!(all_reversed(&buffer, "line 04"));
    assert!(none_reversed(&buffer, "line 05"));

    assert_eq!(up(&mut app, 7, 3), Action::Copy("line 03\nline 04".into()));
}

#[test]
fn a_plain_click_selects_nothing_and_behaves_as_today() {
    let mut app = app();
    delta(&mut app, "alpha beta\nshort one\n");
    // The idle app starts focused on the task list.
    assert_eq!(app.focus, FrameFocus::Tasks);
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "alpha");

    // The press still focuses the output frame, exactly like today.
    assert_eq!(down(&mut app, x, y), Action::None);
    assert_eq!(app.focus, FrameFocus::Output);
    // ...but holds the pre-press layout (T23.2): the redraw keeps the text
    // under the pointer and the frame grows on the release. A same-cell
    // drag is jitter, not a drag, and the release is a plain click: no
    // copy, no message, no highlight.
    draw_buffer_of(&app, 40, 24);
    assert_eq!(drag(&mut app, x, y), Action::None);
    assert_eq!(up(&mut app, x, y), Action::None);
    assert_eq!(app.status, None);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(none_reversed(&buffer, "alpha"));
    assert!(none_reversed(&buffer, "short one"));
}

/// An app with the task list focused and twenty output lines overflowing
/// the shrunk output frame's five content rows (T23.2): auto-follow shows
/// only the last five, so the pressed text sits under a layout the press
/// itself is about to grow.
fn overflowing_app() -> App {
    let mut app = app();
    let text: String = (1..=20).map(|n| format!("line {n:02}\n")).collect();
    delta(&mut app, &text);
    assert_eq!(app.focus, FrameFocus::Tasks);
    app
}

/// T23.2: a drag started while the output frame is unfocused stays relative
/// to the pressed text. The press focuses the frame but holds the pre-press
/// layout, so the redraw keeps "line 18" under the pointer and a one-cell
/// drag copies exactly the pressed cells.
#[test]
fn a_drag_from_the_unfocused_frame_stays_on_the_pressed_text() {
    let mut app = overflowing_app();
    let buffer = draw_buffer_of(&app, 40, 24);
    // The shrunk frame shows only the last five lines.
    assert!(!draw(&app, 40, 24).contains("line 15"));
    let (x, y) = find(&buffer, "line 18");

    // The press focuses the output frame, but the redraw holds the
    // pre-press layout: "line 18" has not moved.
    assert_eq!(down(&mut app, x, y), Action::None);
    assert_eq!(app.focus, FrameFocus::Output);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert_eq!(find(&buffer, "line 18"), (x, y));

    // A one-cell drag sideways and the release copy exactly the two pressed
    // cells, not a range many lines away.
    assert_eq!(drag(&mut app, x + 1, y), Action::None);
    assert_eq!(up(&mut app, x + 1, y), Action::Copy("li".into()));

    // The release grows the frame: an older line is visible now, and the
    // highlight sits on the copied cells at their new position.
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(draw(&app, 40, 24).contains("line 12"));
    let (nx, ny) = find(&buffer, "line 18");
    assert_ne!((nx, ny), (x, y), "the grown frame moved the text");
    for (i, c) in "li".chars().enumerate() {
        let cell = &buffer[(nx + i as u16, ny)];
        assert_eq!(cell.symbol(), c.to_string());
        assert!(
            cell.modifier.contains(Modifier::REVERSED),
            "the copied cell ({}, {ny}) stays highlighted",
            nx + i as u16
        );
    }
    assert!(
        !buffer[(nx + 2, ny)].modifier.contains(Modifier::REVERSED),
        "the neighbour cell is not part of the selection"
    );
}

/// T23.2: the same hold covers a release that never sent a Drag -- the Up
/// one cell over re-resolves the head against the held layout and copies
/// the same two cells.
#[test]
fn an_up_without_a_drag_from_the_unfocused_frame_copies_the_pressed_cells() {
    let mut app = overflowing_app();
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "line 18");

    assert_eq!(down(&mut app, x, y), Action::None);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert_eq!(find(&buffer, "line 18"), (x, y), "the layout is held");

    assert_eq!(up(&mut app, x + 1, y), Action::Copy("li".into()));
}

/// T23.2: a same-cell press and release on the unfocused frame is still a
/// plain click -- it copies nothing and highlights nothing -- and the next
/// draw shows the grown frame.
#[test]
fn a_plain_click_on_the_unfocused_frame_grows_it_on_the_release() {
    let mut app = overflowing_app();
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "line 18");

    assert_eq!(down(&mut app, x, y), Action::None);
    assert_eq!(app.focus, FrameFocus::Output);
    draw_buffer_of(&app, 40, 24);
    assert_eq!(up(&mut app, x, y), Action::None);
    assert_eq!(app.status, None);

    // The release dropped the hold: the frame has grown, an older line is
    // visible, and nothing is highlighted.
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(draw(&app, 40, 24).contains("line 10"));
    assert!(none_reversed(&buffer, "line 18"));
}

#[test]
fn the_highlight_survives_the_copied_message_and_clears_on_the_next_click() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(&mut app, "alpha beta\nshort one\n");
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "alpha");

    down(&mut app, x, y);
    drag(&mut app, x + 4, y);
    assert_eq!(up(&mut app, x + 4, y), Action::Copy("alpha".into()));
    assert_eq!(
        app.status.as_deref(),
        Some("Copied 1 line to the clipboard.")
    );

    // The redraw that adds the "Copied" message resizes the frame but keeps
    // the highlight.
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(all_reversed(&buffer, "alpha"));
    assert!(none_reversed(&buffer, "beta"));
    assert!(draw(&app, 40, 24).contains("Copied 1 line to the clipboard."));

    // The next click -- here on a task row -- clears it.
    let (tx, ty) = find(&buffer, "scaffold");
    assert_eq!(down(&mut app, tx, ty), Action::None);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(none_reversed(&buffer, "alpha"));
}

#[test]
fn the_highlight_clears_on_a_tab_switch_by_key_and_by_click() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    let one = AgentSlot::Agent(1);
    let two = AgentSlot::Agent(2);

    // A selection on the main stream survives the tabs appearing (T29.1):
    // the orchestrator tab, selected by default, is the main stream itself.
    delta(&mut app, "main stream text\n");
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "main stream text");
    down(&mut app, x, y);
    drag(&mut app, x + 20, y);
    assert_eq!(
        up(&mut app, x + 20, y),
        Action::Copy("main stream text".into())
    );
    started(&mut app, one);
    started(&mut app, two);
    slotted_delta(&mut app, "tab one text\n", one);
    slotted_delta(&mut app, "tab two text\n", two);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(all_reversed(&buffer, "main stream text"));

    // A tab switch by key drops the highlight: Right reaches agent 1 from
    // the orchestrator...
    press(&mut app, KeyCode::Right);
    assert_eq!(app.run.tabs.as_ref().unwrap().selected, one);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(none_reversed(&buffer, "tab one text"));
    // ...and switching back stays cleared: the selection is gone, not parked.
    press(&mut app, KeyCode::Left);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(none_reversed(&buffer, "main stream text"));

    // Select agent 1's text, then switch away and back by key.
    press(&mut app, KeyCode::Right);
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "tab one text");
    down(&mut app, x, y);
    drag(&mut app, x + 20, y);
    assert_eq!(up(&mut app, x + 20, y), Action::Copy("tab one text".into()));
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(all_reversed(&buffer, "tab one text"));
    press(&mut app, KeyCode::Left);
    draw_buffer_of(&app, 40, 24);
    press(&mut app, KeyCode::Right);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(none_reversed(&buffer, "tab one text"));

    // Select again, then switch by clicking the other tab. The tabs are
    // clicked by their recorded areas: identical agents keep identical
    // names, so the label text is ambiguous.
    let (x, y) = find(&buffer, "tab one text");
    down(&mut app, x, y);
    drag(&mut app, x + 20, y);
    assert!(matches!(up(&mut app, x + 20, y), Action::Copy(_)));
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(all_reversed(&buffer, "tab one text"));
    let area = app
        .layout
        .tab_areas
        .borrow()
        .iter()
        .find(|(slot, _)| *slot == two)
        .map(|(_, area)| *area)
        .expect("agent 2's tab is drawn");
    assert_eq!(down(&mut app, area.x, area.y), Action::None);
    assert_eq!(app.run.tabs.as_ref().unwrap().selected, two);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(none_reversed(&buffer, "tab two text"));
    // Clicking back stays cleared too.
    let area = app
        .layout
        .tab_areas
        .borrow()
        .iter()
        .find(|(slot, _)| *slot == one)
        .map(|(_, area)| *area)
        .expect("agent 1's tab is drawn");
    assert_eq!(down(&mut app, area.x, area.y), Action::None);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(none_reversed(&buffer, "tab one text"));
}

#[test]
fn the_highlight_clears_on_a_resize() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(&mut app, "alpha beta\nshort one\n");
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "alpha");

    down(&mut app, x, y);
    drag(&mut app, x + 20, y);
    assert_eq!(up(&mut app, x + 20, y), Action::Copy("alpha beta".into()));
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(all_reversed(&buffer, "alpha beta"));

    // Drawing at a different terminal size drops the selection.
    let buffer = draw_buffer_of(&app, 40, 20);
    assert!(none_reversed(&buffer, "alpha beta"));
}

#[test]
fn thinking_text_copies_as_rendered() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    app.apply(EngineEvent::Agent {
        event: AgentEvent::Thinking {
            text: "## Plan\nRead `task.rs` first.".into(),
        },
        slot: None,
    });
    let buffer = draw_buffer_of(&app, 40, 24);
    let (px, py) = find(&buffer, "Plan");
    let (rx, ry) = find(&buffer, "Read task.rs first.");

    // Select from the heading through the end of the second markdown row:
    // the markers are stripped and the rows join with \n.
    down(&mut app, px, py);
    drag(&mut app, rx + 20, ry);
    assert_eq!(
        up(&mut app, rx + 20, ry),
        Action::Copy("Plan\nRead task.rs first.".into())
    );
}

#[test]
fn a_cjk_selection_maps_columns_by_display_width() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(&mut app, "AB你CD\n");
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "AB");

    // 你 occupies two columns, so 'C' sits at x + 4 and 'D' at x + 5;
    // pointing at them selects exactly "CD", not the char-index neighbours.
    down(&mut app, x + 4, y);
    drag(&mut app, x + 5, y);
    assert_eq!(up(&mut app, x + 5, y), Action::Copy("CD".into()));
}

/// T23.3: an app whose output line mixes the emoji cluster kinds that broke
/// the per-char column map: ⚠️ (a presentation sequence, drawn 2 columns,
/// 2 chars), 👍🏽 (a modifier sequence, drawn 2, 2 chars) and 👨‍👩‍👧 (a ZWJ
/// sequence, drawn 2, 5 chars).
fn emoji_app() -> App {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(&mut app, "⚠️ab 👍🏽cd 👨‍👩‍👧ef\n");
    app
}

/// T23.3: hit testing, highlighting and extraction work on whole grapheme
/// clusters at the display widths ratatui draws. The line's columns are
/// ⚠️ 0-1, a 2, b 3, space 4, 👍🏽 5-6, c 7, d 8, space 9, 👨‍👩‍👧 10-11,
/// e 12, f 13, with the text origin at (1, 2); cells are addressed by
/// column offset because the wide clusters leave unset trailing cells that
/// `find` cannot match. Each drag gets a fresh app so the previous case's
/// "Copied" message never moves the text under the next one.
#[test]
fn a_selection_maps_emoji_by_grapheme_clusters() {
    // A drag over the columns of "ab" copies "ab" and highlights exactly
    // those two cells, not their neighbours.
    let mut app = emoji_app();
    let buffer = draw_buffer_of(&app, 40, 24);
    assert_eq!(buffer[(3, 2)].symbol(), "a");
    assert_eq!(buffer[(8, 2)].symbol(), "c");
    assert_eq!(buffer[(13, 2)].symbol(), "e");
    assert_eq!(down(&mut app, 3, 2), Action::None);
    assert_eq!(drag(&mut app, 4, 2), Action::None);
    let buffer = draw_buffer_of(&app, 40, 24);
    for (x, symbol) in [(3u16, "a"), (4, "b")] {
        let cell = &buffer[(x, 2)];
        assert_eq!(cell.symbol(), symbol);
        assert!(
            cell.modifier.contains(Modifier::REVERSED),
            "the copied cell ({x}, 2) is highlighted"
        );
    }
    for x in [2u16, 5] {
        assert!(
            !buffer[(x, 2)].modifier.contains(Modifier::REVERSED),
            "the neighbour cell ({x}, 2) is not highlighted"
        );
    }
    assert_eq!(up(&mut app, 4, 2), Action::Copy("ab".into()));

    // The same over the columns of "cd" and of "ef".
    let mut app = emoji_app();
    draw_buffer_of(&app, 40, 24);
    down(&mut app, 8, 2);
    drag(&mut app, 9, 2);
    assert_eq!(up(&mut app, 9, 2), Action::Copy("cd".into()));
    let mut app = emoji_app();
    draw_buffer_of(&app, 40, 24);
    down(&mut app, 13, 2);
    drag(&mut app, 14, 2);
    assert_eq!(up(&mut app, 14, 2), Action::Copy("ef".into()));

    // Either column of a wide cluster hits it: a drag from the second
    // column of 👍🏽 to c copies the whole cluster plus the c.
    let mut app = emoji_app();
    draw_buffer_of(&app, 40, 24);
    down(&mut app, 7, 2);
    drag(&mut app, 8, 2);
    assert_eq!(up(&mut app, 8, 2), Action::Copy("👍🏽c".into()));
}

/// T23.3: a selection ending on a decomposed accented letter keeps its
/// combining mark -- the whole cluster, not the base char, is the unit.
#[test]
fn a_selection_ending_on_a_decomposed_letter_keeps_its_combining_mark() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(&mut app, "cafe\u{301} ok\n");
    let buffer = draw_buffer_of(&app, 40, 24);
    // Columns: c 0, a 1, f 2, e + combining acute 3, space 4, o 5, k 6,
    // with the text origin at (1, 2).
    assert_eq!(find(&buffer, "caf"), (1, 2));
    assert_eq!(buffer[(4, 2)].symbol(), "e\u{301}");

    // A drag over columns 0-3 ends on the accented cluster: the copy keeps
    // the combining mark the per-char walk used to drop.
    assert_eq!(down(&mut app, 1, 2), Action::None);
    assert_eq!(drag(&mut app, 4, 2), Action::None);
    let buffer = draw_buffer_of(&app, 40, 24);
    for x in 1u16..=4 {
        assert!(
            buffer[(x, 2)].modifier.contains(Modifier::REVERSED),
            "the copied cell ({x}, 2) is highlighted"
        );
    }
    assert!(!buffer[(5, 2)].modifier.contains(Modifier::REVERSED));
    assert_eq!(up(&mut app, 4, 2), Action::Copy("cafe\u{301}".into()));
}

/// T23.3: wrapping is by display columns over whole clusters, so a wide
/// cluster that no longer fits moves whole to the next row instead of
/// splitting across rows or overflowing the row, and a selection across
/// the break copies the full original line.
#[test]
fn a_wrap_moves_a_wide_cluster_whole_to_the_next_row() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    let line = format!("{}⚠️z", "x".repeat(37));
    delta(&mut app, &format!("{line}\n"));
    let buffer = draw_buffer_of(&app, 40, 24);
    // The text rect is 38 columns: the 37 x's fill the first row's columns
    // 0-36, and the two-column ⚠️ moves whole to the second row, followed
    // by the z. Unset cells (the unfilled column, the emoji's trailing
    // column) read as a space.
    assert_eq!(buffer[(37, 2)].symbol(), "x");
    assert_eq!(buffer[(38, 2)].symbol(), " ");
    assert_eq!(buffer[(1, 3)].symbol(), "⚠️");
    assert_eq!(buffer[(2, 3)].symbol(), " ");
    assert_eq!(buffer[(3, 3)].symbol(), "z");

    // Selecting from the first x across the break to the z copies the
    // whole line: the wrap is invisible to the extraction.
    assert_eq!(down(&mut app, 1, 2), Action::None);
    assert_eq!(drag(&mut app, 3, 3), Action::None);
    assert_eq!(up(&mut app, 3, 3), Action::Copy(line));
}

/// R23.4: the copy drops every control char but newline and tab -- ratatui
/// draws none of them, and a pasted ESC or CR would be hidden terminal input.
/// The printable remainder of an escape sequence stays, as drawn.
#[test]
fn a_copy_drops_control_characters_except_newline_and_tab() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(
        &mut app,
        "a\u{1b}[201~b\u{8}c\u{7}d\re\u{9b}f\u{7f}g\th \u{1b}\nnext\r\nlast\n",
    );
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "a[201~");
    let (lx, ly) = find(&buffer, "last");

    down(&mut app, x, y);
    drag(&mut app, lx + 20, ly);
    assert_eq!(
        up(&mut app, lx + 20, ly),
        Action::Copy("a[201~bcdefg\th\nnext\nlast".into())
    );
}

#[test]
fn an_open_modal_swallows_the_drag() {
    let mut app = app();
    app.focus = FrameFocus::Output;
    delta(&mut app, "alpha beta\nshort one\n");
    let buffer = draw_buffer_of(&app, 40, 24);
    let (x, y) = find(&buffer, "alpha");

    // The m menu open over the view: the drag never reaches the selection.
    press(&mut app, KeyCode::Char('m'));
    assert_eq!(down(&mut app, x, y), Action::None);
    assert_eq!(drag(&mut app, x + 10, y + 1), Action::None);
    assert_eq!(up(&mut app, x + 10, y + 1), Action::None);

    press(&mut app, KeyCode::Esc);
    let buffer = draw_buffer_of(&app, 40, 24);
    assert!(none_reversed(&buffer, "alpha"));
    assert!(none_reversed(&buffer, "short one"));
    assert_eq!(app.status, None);
}
